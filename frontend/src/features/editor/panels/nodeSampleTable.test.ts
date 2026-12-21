import { expect, test } from "vitest";
import { nodeSampleTable, rowRecord, sampleCell } from "./nodeSampleTable";

test("keeps sample and row identities, typed cells and absent fields", () => {
  const table = nodeSampleTable([
    {
      id: 6,
      value: [
        { code: "A", score: 0 },
        { code: "B", score: null, active: false },
      ],
    },
    { id: 9, value: [] },
  ]);
  expect(table.fields).toEqual(["code", "score", "active"]);
  expect(table.valueColumn).toBe(true);
  expect(table.rows.map(({ sample, entry }) => [sample, entry])).toEqual([
    [1, 1],
    [1, 2],
    [2, undefined],
  ]);
  expect(
    table.rows.map(({ value }) => sampleCell(rowRecord(value), "score")),
  ).toEqual(["0", "null", undefined]);
  expect(
    table.rows.map(({ value }) => sampleCell(rowRecord(value), "active")),
  ).toEqual([undefined, "false", undefined]);
  expect(
    sampleCell(rowRecord(JSON.parse('{"__proto__":null}')), "__proto__"),
  ).toBe("null");
  expect(sampleCell(rowRecord({ name: "A" }), "constructor")).toBeUndefined();
});

test("caps rows and columns without altering the supplied samples", () => {
  const value = Array.from({ length: 33 }, () =>
    Object.fromEntries(Array.from({ length: 17 }, (_, i) => [`col${i}`, i])),
  );
  const report = nodeSampleTable([{ id: 0, value }]);
  expect([report.rows.length, report.fields.length, report.truncated]).toEqual([
    30,
    12,
    true,
  ]);
  expect(value).toHaveLength(33);
  expect(Object.keys(value[0] ?? {})).toHaveLength(17);
});
