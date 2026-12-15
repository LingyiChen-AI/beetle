// 还没有分身时的空状态（照原型 docs/mockups/avatar.html#empty）：说明分身做什么，点按钮进创建向导。
import { ArrowRight, Plus, UsersRound } from "lucide-react";
import { Fragment } from "react";

const FLOW = ["有人找你", "分身用你的 skill 处理", "拟好回复", "你点发送 / 自动发"];

export default function AvatarEmpty({ onCreate }: { onCreate?: () => void }) {
  return (
    <div className="av-page av-empty">
      <div className="in">
        <div className="big">
          <UsersRound />
        </div>
        <h2>给自己建一个分身</h2>
        <p>
          分身替你盯私聊和群里 @你 的消息，用你选的 skill 去查、去处理，再用你的口吻拟好回复。
          <br />
          可以每条都等你点发送，也可以让简单的事直接发、或者全部托管。
        </p>
        <div className="av-flow" style={{ justifyContent: "center" }}>
          {FLOW.map((n, i) => (
            <Fragment key={n}>
              {i > 0 && <ArrowRight className="ar" />}
              <span className="nd">{n}</span>
            </Fragment>
          ))}
        </div>
        {onCreate && (
          <button type="button" className="btn btn-pri tr" style={{ height: 36, padding: "0 18px" }} onClick={onCreate}>
            <Plus />
            创建我的分身
          </button>
        )}
      </div>
    </div>
  );
}
