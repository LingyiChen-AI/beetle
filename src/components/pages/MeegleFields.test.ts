import { describe, expect, test } from "vitest";
import type { MeegleForm, MeegleTarget } from "../../api";
import { emptyMeegle, isRelated, syncFields } from "./MeegleFields";

const field = (field_key: string, field_name: string, field_type: string): MeegleForm["fields"][number] =>
  ({ field_key, field_name, field_type, options: [], default: null, auto: null }) as unknown as MeegleForm["fields"][number];

describe("关联工作项字段（如「工单发现版本」）", () => {
  test("识别关联工作项类型", () => {
    expect(isRelated("work_item_related_select")).toBe(true);
    expect(isRelated("workitem_related_multi_select")).toBe(true);
    expect(isRelated("select")).toBe(false);
    expect(isRelated("multi_text")).toBe(false);
  });

  test("整理字段时总是交给 AI 判断，旧配置里的固定文字丢掉", () => {
    const t: MeegleTarget = {
      ...emptyMeegle(),
      project_key: "pk",
      work_item_type: "issue",
      fields: [{ field_key: "field_3d90a0", field_name: "工单发现版本", value: "2.4.2", label: "2.4.2" }],
    };
    const form = { fields: [field("field_3d90a0", "工单发现版本", "work_item_related_select")], roles: [], suggested_role: null } as unknown as MeegleForm;
    const r = syncFields(t, form);
    expect(r.fields).toEqual([]);
    expect(r.ai_fields.map((f) => f.field_key)).toEqual(["field_3d90a0"]);
  });
});
