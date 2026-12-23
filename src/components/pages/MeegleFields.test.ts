import { describe, expect, test } from "vitest";
import type { MeegleForm, MeegleTarget } from "../../api";
import { emptyMeegle, isRelated, syncFields } from "./MeegleFields";

const field = (field_key: string, field_name: string, field_type: string): MeegleForm["fields"][number] =>
  ({ field_key, field_name, field_type, options: [], default: null, auto: null, related: [] }) as unknown as MeegleForm["fields"][number];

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

  test("固定选了某个版本（工作项 id）就保留，并带上字段类型", () => {
    const t: MeegleTarget = {
      ...emptyMeegle(),
      project_key: "pk",
      fields: [{ field_key: "field_3d90a0", field_name: "工单发现版本", value: "7172825369", label: "2.4.3" }],
    };
    const form = { fields: [field("field_3d90a0", "工单发现版本", "workitem_related_select")], optional: [], roles: [], suggested_role: null } as unknown as MeegleForm;
    const r = syncFields(t, form);
    expect(r.fields).toEqual([{ field_key: "field_3d90a0", field_name: "工单发现版本", value: "7172825369", label: "2.4.3", field_type: "workitem_related_select" }]);
    expect(r.ai_fields).toEqual([]);
  });

  test("设成「自动选最小版本」后重新读取表单，选法保留", () => {
    const t: MeegleTarget = {
      ...emptyMeegle(),
      project_key: "pk",
      ai_fields: [{ field_key: "field_3d90a0", field_name: "工单发现版本", field_type: "workitem_related_select", options: [], fallback: null, pick: "min" }],
    };
    const form = { fields: [field("field_3d90a0", "工单发现版本", "workitem_related_select")], optional: [], roles: [], suggested_role: null } as unknown as MeegleForm;
    expect(syncFields(t, form).ai_fields[0].pick).toBe("min");
  });
});

describe("选填字段", () => {
  const form = {
    fields: [],
    optional: [field("severity", "严重程度", "select"), field("tags", "标签", "multi_select")],
    roles: [],
    suggested_role: null,
  } as unknown as MeegleForm;

  test("没加过的选填字段不出现；加过的保留并标成选填", () => {
    const r1 = syncFields({ ...emptyMeegle(), project_key: "pk" }, form);
    expect(r1).toEqual({ fields: [], ai_fields: [] });
    const t: MeegleTarget = {
      ...emptyMeegle(),
      project_key: "pk",
      fields: [{ field_key: "tags", field_name: "标签", value: "[\"x\"]", label: "x" }],
      ai_fields: [{ field_key: "severity", field_name: "严重程度", field_type: "select", options: [], fallback: null }],
    };
    const r2 = syncFields(t, form);
    expect(r2.fields.map((f) => f.field_key)).toEqual(["tags"]);
    expect(r2.ai_fields).toMatchObject([{ field_key: "severity", optional: true }]);
  });
});

describe("填写说明", () => {
  test("重新读取表单（刷新选项）时，必填和选填字段写的填写说明都保留", () => {
    const opt = (id: string) => ({ id, name: id });
    const prio = { ...field("priority", "优先级", "select"), options: [opt("P0"), opt("P1")] };
    const sev = { ...field("severity", "严重程度", "select"), options: [opt("高"), opt("低")] };
    const form = { fields: [prio], optional: [sev], roles: [], suggested_role: null } as unknown as MeegleForm;
    const t: MeegleTarget = {
      ...emptyMeegle(),
      project_key: "pk",
      ai_fields: [
        { field_key: "priority", field_name: "优先级", field_type: "select", options: [opt("P0")], fallback: null, hint: "误退款选 P0" },
        { field_key: "severity", field_name: "严重程度", field_type: "select", options: [opt("高")], fallback: null, optional: true, hint: "资损选高" },
      ],
    };
    const r = syncFields(t, form);
    expect(r.ai_fields.map((f) => [f.field_key, f.hint])).toEqual([
      ["priority", "误退款选 P0"],
      ["severity", "资损选高"],
    ]);
    expect(r.ai_fields[0].options.map((o) => o.id)).toEqual(["P0"]);
  });
});
