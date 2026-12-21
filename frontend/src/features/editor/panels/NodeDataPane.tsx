import { useEngineStore } from "@/hooks/useEngineSocket";
import { useLocale } from "@/i18n";
import { nodeDataPreview } from "./nodeDataPreview";

export function NodeDataPane({
  flowId,
  canvasId,
  mode,
}: {
  flowId: string | null;
  canvasId: string;
  mode: "input" | "output";
}) {
  const locale = useLocale();
  const runtimeId = useEngineStore((s) =>
    Object.keys(s.nodeMap).find((id) => s.nodeMap[id] === canvasId),
  );
  const logs = useEngineStore((s) => s.logs);
  const samples = nodeDataPreview(logs, flowId, runtimeId)[mode];
  return (
    <div className="space-y-3">
      <p className="text-xs leading-relaxed text-slate-400">
        {locale === "vi"
          ? "Tối đa 12 mẫu JSON từ lượt chạy đang mở. Một số nội dung có thể được che hoặc cắt ngắn."
          : "Up to 12 JSON samples from the current run. Some content may be masked or truncated."}
      </p>
      {samples.length ? (
        <ol className="space-y-2">
          {samples.map(({ id, value }, index) => (
            <li
              key={id}
              className="overflow-hidden rounded-md border border-slate-700"
            >
              <div className="border-b border-slate-700 px-3 py-1.5 text-xs text-slate-400">
                {locale === "vi" ? "Mẫu" : "Sample"} {index + 1}
              </div>
              <pre className="max-h-64 overflow-auto bg-slate-950 p-3 text-xs leading-relaxed text-slate-200">
                {JSON.stringify(value, null, 2)}
              </pre>
            </li>
          ))}
        </ol>
      ) : (
        <p className="rounded-lg border border-dashed border-slate-700 p-4 text-sm text-slate-300">
          {locale === "vi"
            ? "Chưa có mẫu cho node này. Chạy workflow từ editor và giữ trang mở để xem dữ liệu nếu lượt chạy có ghi nhận."
            : "No samples for this node yet. Run the workflow from the editor and keep this page open to view any captured data."}
        </p>
      )}
    </div>
  );
}
