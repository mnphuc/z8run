import { describe, expect, it } from "vitest";
import { FIELD_REGISTRY } from "./fieldRegistry";
import { NODE_DEFINITIONS, NODE_ICON_MAP } from "./nodeDefinitions";

describe("Google Calendar connector", () => {
  it("exposes the calendar reader, bounded settings and explicit output ports", () => {
    const node = NODE_DEFINITIONS.find(
      (candidate) => candidate.type === "google-calendar",
    );
    expect(node?.label).toBe("Google Calendar");
    expect(node?.outputs.map((port) => port.id)).toEqual(["output", "error"]);
    expect(node?.defaultConfig).toEqual({
      calendarId: "primary",
      timeMin: "",
      timeMax: "",
      pageSize: 50,
      pageToken: "",
      token: "",
    });
    expect(NODE_ICON_MAP[node?.icon ?? ""]).toBeDefined();
    expect(FIELD_REGISTRY["google-calendar:pageSize"]).toMatchObject({
      min: 1,
      max: 100,
    });
    expect(FIELD_REGISTRY["google-calendar:token"]?.placeholder).toMatch(
      /^vault:/,
    );
  });
});
