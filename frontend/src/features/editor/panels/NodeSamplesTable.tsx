import { useLocale } from "@/i18n";
import type { NodeDataSample } from "./nodeDataPreview";
import { nodeSampleTable, rowRecord, sampleCell } from "./nodeSampleTable";

export function NodeSamplesTable({ samples }: { samples: NodeDataSample[] }) {
  const vi = useLocale() === "vi";
  const { rows, fields, truncated, valueColumn } = nodeSampleTable(samples);
  return (
    <div className="space-y-2">
      <div className="max-w-full overflow-x-auto rounded-md border border-slate-700">
        <table className="w-full border-collapse bg-slate-950 text-left text-xs">
          <caption className="sr-only">
            {vi ? "Bảng dữ liệu mẫu" : "Sample data table"}
          </caption>
          <thead className="bg-slate-800 text-slate-200">
            <tr>
              <th scope="col" className="whitespace-nowrap px-2 py-2">
                {vi ? "Mẫu" : "Sample"}
              </th>
              {fields.map((field) => (
                <th
                  scope="col"
                  key={field}
                  className="whitespace-nowrap px-2 py-2"
                >
                  {field}
                </th>
              ))}
              {valueColumn && (
                <th scope="col" className="whitespace-nowrap px-2 py-2">
                  {vi ? "Giá trị" : "Value"}
                </th>
              )}
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const record = rowRecord(row.value);
              return (
                <tr key={row.key} className="border-t border-slate-800">
                  <th
                    scope="row"
                    className="whitespace-nowrap px-2 py-2 font-normal text-slate-400"
                  >
                    {row.sample}
                    {row.entry ? `.${row.entry}` : ""}
                  </th>
                  {fields.map((field) => (
                    <td
                      key={field}
                      className="max-w-60 break-all px-2 py-2 align-top font-mono text-slate-200"
                    >
                      {sampleCell(record, field) ?? "—"}
                    </td>
                  ))}
                  {valueColumn && (
                    <td className="max-w-60 break-all px-2 py-2 align-top font-mono text-slate-200">
                      {record ? "—" : JSON.stringify(row.value)}
                    </td>
                  )}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {truncated && (
        <p className="text-xs text-slate-400">
          {vi
            ? "Bảng giới hạn 30 dòng và 12 trường. Mở JSON để xem toàn bộ mẫu đã ghi nhận."
            : "The table is limited to 30 rows and 12 fields. Open JSON for the full captured samples."}
        </p>
      )}
    </div>
  );
}
