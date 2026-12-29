//! 运行队列：所有机器人同一套规则——整体并发不超过机器人的「同时运行数」，同一个群的任务也并行；
//! 只有续聊同一个会话的任务（`lane`）严格串行，免得两次运行同时续一个会话。
//! 队列本身不关心怎么运行任务，由调用方给一个执行器（Task 11 里接 `run_once`）。

use super::Job;
use futures_util::future::BoxFuture;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// 执行器：拿到任务和取消令牌，返回一个跑完即结束的 future。
pub type Executor = Arc<dyn Fn(Job, CancellationToken) -> BoxFuture<'static, ()> + Send + Sync>;

struct Pending {
    id: String,
    job: Job,
    token: CancellationToken,
    done: oneshot::Sender<()>,
}

#[derive(Default)]
struct State {
    pending: VecDeque<Pending>,
    running_lanes: HashSet<String>,
    running: HashMap<String, CancellationToken>,
}

struct Inner {
    concurrency: usize,
    executor: Executor,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct Queue {
    inner: Arc<Inner>,
}

/// 提交后的句柄。`id` 用于取消；`finished()` 等任务跑完。
pub struct JobHandle {
    pub id: String,
    /// 提交时没能马上运行：前面还有几个任务（运行中 + 排在它前面的）；马上开始运行为 None。
    pub ahead: Option<usize>,
    done: oneshot::Receiver<()>,
}

impl JobHandle {
    /// 任务跑完返回 true；排队中被取消（从未执行）返回 false。
    pub async fn finished(self) -> bool {
        self.done.await.is_ok()
    }
}

/// 任务结束（含 executor panic）时释放槽位并继续调度。
struct Release {
    inner: Arc<Inner>,
    id: String,
    lane: String,
}

/// 串行通道：续聊的任务按会话 id 串行；新会话每次运行各自一条（不互相等待）。
fn lane(job: &Job) -> String {
    match &job.resume {
        Some(session) => format!("session:{session}"),
        None => format!("run:{}", job.run_id),
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.running.remove(&self.id);
            st.running_lanes.remove(&self.lane);
        }
        pump(&self.inner);
    }
}

fn pump(inner: &Arc<Inner>) {
    loop {
        let next = {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.running.len() >= inner.concurrency {
                return;
            }
            let Some(pos) = st
                .pending
                .iter()
                .position(|p| !st.running_lanes.contains(&lane(&p.job)))
            else {
                return;
            };
            let p = st.pending.remove(pos).expect("position is valid");
            st.running_lanes.insert(lane(&p.job));
            st.running.insert(p.id.clone(), p.token.clone());
            p
        };
        let inner2 = inner.clone();
        tokio::spawn(async move {
            let Pending { id, job, token, done } = next;
            let _release = Release { inner: inner2.clone(), id, lane: lane(&job) };
            (inner2.executor)(job, token).await;
            let _ = done.send(());
        });
    }
}

impl Queue {
    /// `concurrency` 至少按 1 处理。必须在 tokio 运行时内使用。
    pub fn new(concurrency: u32, executor: Executor) -> Self {
        Queue {
            inner: Arc::new(Inner {
                concurrency: concurrency.max(1) as usize,
                executor,
                state: Mutex::new(State::default()),
            }),
        }
    }

    pub fn submit(&self, job: Job) -> JobHandle {
        let id = job.run_id.clone();
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pending.push_back(Pending {
                id: id.clone(),
                job,
                token: CancellationToken::new(),
                done: tx,
            });
        }
        pump(&self.inner);
        let ahead = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.pending.iter().position(|p| p.id == id).map(|pos| st.running.len() + pos)
        };
        JobHandle { id, ahead, done: rx }
    }

    /// 取消：运行中的任务取消其令牌；排队中的直接移除。返回是否找到该任务。
    pub fn cancel(&self, id: &str) -> bool {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(token) = st.running.get(id) {
            token.cancel();
            return true;
        }
        if let Some(pos) = st.pending.iter().position(|p| p.id == id) {
            st.pending.remove(pos);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feishu::transport::IncomingMessage;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{Semaphore, mpsc};

    fn job(chat: &str, mid: &str) -> Job {
        Job {
            run_id: format!("run_{mid}"),
            bot_id: "b1".into(),
            msg: IncomingMessage {
                message_id: mid.into(),
                chat_id: chat.into(),
                sender_open_id: "ou_x".into(),
                sender_union_id: None,
                text: "t".into(),
                is_group: true,
                mentions_bot: true,
                message_type: "text".into(),
                parent_id: None,
                root_id: None,
                create_time_ms: 0,
                mention_union_ids: vec![],
                from_bot: false,
                ..Default::default()
            },
            resume: None,
            needs_onboard: false,
            pr: None,
            choice: None,
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn ahead_counts_running_and_pending() {
        let gate = Arc::new(Semaphore::new(0));
        let g = gate.clone();
        let exec: Executor = Arc::new(move |_j: Job, _t| {
            let g = g.clone();
            Box::pin(async move {
                g.acquire().await.unwrap().forget();
            })
        });
        let q = Queue::new(1, exec);
        let h1 = q.submit(job("oc_a", "m1"));
        let h2 = q.submit(job("oc_a", "m2"));
        let h3 = q.submit(job("oc_b", "m3"));
        assert_eq!(h1.ahead, None, "马上开始运行");
        assert_eq!(h2.ahead, Some(1));
        assert_eq!(h3.ahead, Some(2));
        gate.add_permits(3);
        assert!(h1.finished().await && h2.finished().await && h3.finished().await);
    }

    #[tokio::test]
    async fn same_session_runs_serially() {
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let gate = Arc::new(Semaphore::new(0));
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<String>();
        let ev = events.clone();
        let g = gate.clone();
        let exec: Executor = Arc::new(move |j: Job, _t| {
            let (ev, g, tx) = (ev.clone(), g.clone(), started_tx.clone());
            Box::pin(async move {
                let m = j.msg.message_id.clone();
                ev.lock().unwrap().push(format!("start {m}"));
                let _ = tx.send(m.clone());
                g.acquire().await.unwrap().forget();
                ev.lock().unwrap().push(format!("end {m}"));
            })
        });
        // 并发上限 2，续聊同一个会话的两次运行仍然串行
        let q = Queue::new(2, exec);
        let mut j1 = job("oc_a", "m1");
        j1.resume = Some("s1".into());
        let mut j2 = job("oc_a", "m2");
        j2.resume = Some("s1".into());
        let h1 = q.submit(j1);
        let h2 = q.submit(j2);
        assert_eq!(started_rx.recv().await.unwrap(), "m1");
        settle().await;
        assert_eq!(*events.lock().unwrap(), vec!["start m1"]);
        gate.add_permits(2);
        assert!(h1.finished().await);
        assert!(h2.finished().await);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["start m1", "end m1", "start m2", "end m2"]
        );
    }

    #[tokio::test]
    async fn same_group_runs_in_parallel_up_to_limit() {
        let cur = Arc::new(AtomicUsize::new(0));
        let max = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Semaphore::new(0));
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
        let (c, m, g) = (cur.clone(), max.clone(), gate.clone());
        let exec: Executor = Arc::new(move |_j: Job, _t| {
            let (c, m, g, tx) = (c.clone(), m.clone(), g.clone(), started_tx.clone());
            Box::pin(async move {
                let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                m.fetch_max(n, Ordering::SeqCst);
                let _ = tx.send(());
                g.acquire().await.unwrap().forget();
                c.fetch_sub(1, Ordering::SeqCst);
            })
        });
        let q = Queue::new(2, exec);
        // 同一个群的两条新消息也并行，只受总并发限制
        let hs: Vec<_> = ["oc_a", "oc_a", "oc_b"]
            .iter()
            .enumerate()
            .map(|(i, c)| q.submit(job(c, &format!("m{i}"))))
            .collect();
        started_rx.recv().await.unwrap();
        started_rx.recv().await.unwrap();
        settle().await;
        assert_eq!(cur.load(Ordering::SeqCst), 2, "第三个必须排队等待");
        gate.add_permits(3);
        for h in hs {
            assert!(h.finished().await);
        }
        assert_eq!(max.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn cancel_running_job_cancels_token() {
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
        let exec: Executor = Arc::new(move |_j: Job, t: CancellationToken| {
            let tx = started_tx.clone();
            Box::pin(async move {
                let _ = tx.send(());
                t.cancelled().await;
            })
        });
        let q = Queue::new(1, exec);
        let h = q.submit(job("oc_a", "m1"));
        assert_eq!(h.id, "run_m1");
        started_rx.recv().await.unwrap();
        assert!(q.cancel("run_m1"));
        assert!(h.finished().await);
    }

    #[tokio::test]
    async fn cancel_queued_job_drops_it_without_running() {
        let ran = Arc::new(Mutex::new(Vec::<String>::new()));
        let gate = Arc::new(Semaphore::new(0));
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
        let (r, g) = (ran.clone(), gate.clone());
        let exec: Executor = Arc::new(move |j: Job, _t| {
            let (r, g, tx) = (r.clone(), g.clone(), started_tx.clone());
            Box::pin(async move {
                r.lock().unwrap().push(j.msg.message_id.clone());
                let _ = tx.send(());
                g.acquire().await.unwrap().forget();
            })
        });
        let q = Queue::new(1, exec);
        let h1 = q.submit(job("oc_a", "m1"));
        let h2 = q.submit(job("oc_a", "m2"));
        let h3 = q.submit(job("oc_a", "m3"));
        started_rx.recv().await.unwrap();
        assert!(q.cancel(&h2.id));
        assert!(!q.cancel(&h2.id), "已移除的任务再取消返回 false");
        gate.add_permits(3);
        assert!(h1.finished().await);
        assert!(!h2.finished().await, "排队中被取消的任务从未执行");
        assert!(h3.finished().await);
        assert_eq!(*ran.lock().unwrap(), vec!["m1", "m3"]);
    }

    #[tokio::test]
    async fn panicking_executor_releases_slot() {
        let exec: Executor = Arc::new(move |j: Job, _t| {
            Box::pin(async move {
                if j.msg.message_id == "m1" {
                    panic!("boom");
                }
            })
        });
        let q = Queue::new(1, exec);
        let h1 = q.submit(job("oc_a", "m1"));
        let h2 = q.submit(job("oc_a", "m2"));
        assert!(!h1.finished().await);
        assert!(h2.finished().await);
    }
}
