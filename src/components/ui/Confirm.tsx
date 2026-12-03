// 统一的确认框，替代浏览器原生 window.confirm（WebView 里会显示「tauri.localhost 显示」，样式也和应用不一致）。
// 用法：在根部挂 <ConfirmProvider>，组件里 const confirm = useConfirm(); if (!(await confirm({ ... }))) return;
// 基于 Modal：Esc / 点遮罩 / 右上角关闭 = 取消；打开时聚焦确认按钮，回车即确认；关闭后焦点还给打开前的元素。
// 同时弹出多个确认时排队，一个一个问。
import { CircleHelp, TriangleAlert } from "lucide-react";
import { createContext, useCallback, useContext, useId, useRef, useState, type ReactNode } from "react";
import { Modal } from "./Modal";

export interface ConfirmOptions {
  /** 标题，如「移除群」；不传为「确认」 */
  title?: string;
  /** 正文：要确认的事情和后果 */
  message: ReactNode;
  /** 确认按钮文字，默认「确定」 */
  confirmText?: string;
  /** 取消按钮文字，默认「取消」 */
  cancelText?: string;
  /** 危险操作（删除 / 移除 / 卸载 / 结束进程）：确认按钮和图标用红色 */
  danger?: boolean;
}

/** 弹出确认框；确认返回 true，取消 / Esc / 点遮罩返回 false。 */
export type ConfirmFn = (options: ConfirmOptions) => Promise<boolean>;

interface Pending extends ConfirmOptions {
  id: number;
  resolve: (ok: boolean) => void;
}

const missingProvider: ConfirmFn = () => Promise.reject(new Error("useConfirm 需要在 <ConfirmProvider> 内使用"));

const ConfirmContext = createContext<ConfirmFn>(missingProvider);

export function ConfirmProvider({ children }: { children: ReactNode }) {
  const [queue, setQueue] = useState<Pending[]>([]);
  const seq = useRef(0);

  const confirm = useCallback<ConfirmFn>(
    (options) =>
      new Promise<boolean>((resolve) => {
        seq.current += 1;
        setQueue((q) => [...q, { ...options, id: seq.current, resolve }]);
      }),
    [],
  );

  const settle = (p: Pending, ok: boolean) => {
    p.resolve(ok);
    setQueue((q) => q.filter((x) => x.id !== p.id));
  };

  const cur = queue[0];
  return (
    <ConfirmContext.Provider value={confirm}>
      {children}
      {cur && <ConfirmDialog key={cur.id} options={cur} onDone={(ok) => settle(cur, ok)} />}
    </ConfirmContext.Provider>
  );
}

function ConfirmDialog({ options, onDone }: { options: ConfirmOptions; onDone: (ok: boolean) => void }) {
  const { title = "确认", message, confirmText = "确定", cancelText = "取消", danger } = options;
  const msgId = useId();
  const done = useRef(false);
  const finish = (ok: boolean) => {
    if (done.current) return;
    done.current = true;
    onDone(ok);
  };
  return (
    <Modal
      title={title}
      icon={danger ? TriangleAlert : CircleHelp}
      onClose={() => finish(false)}
      width={420}
      className={`ui-confirm ${danger ? "ui-confirm-danger" : ""}`}
      ariaDescribedBy={msgId}
      testId="confirm-dialog"
      footer={
        <>
          <button type="button" className="btn tr" onClick={() => finish(false)}>
            {cancelText}
          </button>
          <button type="button" className={`btn tr ${danger ? "btn-danger" : "btn-pri"}`} data-autofocus onClick={() => finish(true)}>
            {confirmText}
          </button>
        </>
      }
    >
      <div id={msgId} className="ui-confirm-msg">
        {message}
      </div>
    </Modal>
  );
}

/** 取确认函数；必须在 <ConfirmProvider> 内使用，否则调用时 reject。 */
export const useConfirm = () => useContext(ConfirmContext);
