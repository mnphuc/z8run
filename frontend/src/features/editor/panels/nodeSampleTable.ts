import type { NodeDataSample } from "./nodeDataPreview";

const ROW_LIMIT = 30;
const FIELD_LIMIT = 12;

export function nodeSampleTable(samples: readonly NodeDataSample[]) {
  const fields = new Set<string>();
  let valueColumn = false;
  let truncated = false;
  const rows: {
    key: string;
    sample: number;
    entry?: number;
    value: unknown;
  }[] = [];
  for (const [sample, { id, value }] of samples.entries()) {
    const entries =
      Array.isArray(value) && value.length > 0 ? value : undefined;
    for (const [entry, row] of (entries ?? [value]).entries()) {
      if (rows.length >= ROW_LIMIT) {
        truncated = true;
        break;
      }
      const record = rowRecord(row);
      if (!record) valueColumn = true;
      for (const key of Object.keys(record ?? {})) {
        if (fields.has(key)) continue;
        if (fields.size >= FIELD_LIMIT) {
          truncated = true;
          continue;
        }
        fields.add(key);
      }
      rows.push({
        key: `${id}:${entry}`,
        sample: sample + 1,
        entry: entries ? entry + 1 : undefined,
        value: row,
      });
    }
  }
  return { rows, fields: [...fields], valueColumn, truncated };
}

export function rowRecord(value: unknown): Record<string, unknown> | undefined {
  if (typeof value !== "object" || value === null || Array.isArray(value))
    return;
  if (!Object.keys(value).length) return;
  return value as Record<string, unknown>;
}

export function sampleCell(
  row: Record<string, unknown> | undefined,
  field: string,
) {
  return row && Object.hasOwn(row, field)
    ? JSON.stringify(row[field])
    : undefined;
}
