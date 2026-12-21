import { api } from "@/api/client";
import { useLocale } from "@/i18n";
import { extractErrorMessage } from "@/lib/extractError";
import { Play } from "lucide-react";
import { useState } from "react";
import { z } from "zod";

const examples = new Map<string, unknown>([
  ["json", '{"orderId":"A101","quantity":2}'],
  ["limit", [1, 2, 3]],
  ["mapper", { orderId: "A101", quantity: 2 }],
  ["remove-duplicates", [1, 2, 1, 3]],
  ["split-out", { items: ["A", "B"] }],
]);

export const supportsSingleNodePreview = (type: string) => examples.has(type);

const response = z.object({
  results: z.array(
    z.object({ id: z.string(), port: z.string(), value: z.unknown() }),
  ),
  total: z.number().int().nonnegative(),
  truncated: z.boolean(),
});

export function SingleNodePreview({
  flowId,
  nodeType,
  config,
}: {
  flowId: string;
  nodeType: string;
  config: Record<string, unknown>;
}) {
  const vi = useLocale() === "vi";
  const sample = JSON.stringify(examples.get(nodeType), null, 2);
  const [inputText, setInputText] = useState(sample);
  const [error, setError] = useState("");
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<{
    requestKey: string;
    payload: z.infer<typeof response>;
  }>();
  const configKey = JSON.stringify(config);
  const requestKey = JSON.stringify([inputText, configKey]);
  const current = result?.requestKey === requestKey ? result.payload : null;

  async function execute() {
    if (running) return;
    setResult(undefined);
    setError("");
    let input: unknown;
    try {
      input = JSON.parse(inputText);
    } catch {
      setError(
        vi
          ? "Dữ liệu đầu vào không phải JSON hợp lệ."
          : "Input is not valid JSON.",
      );
      return;
    }
    const request = { nodeType, config, input };
    if (new TextEncoder().encode(JSON.stringify(request)).length > 64 * 1024) {
      setError(
        vi
          ? "Dữ liệu và cấu hình thử vượt 64 KiB."
          : "Test data and settings exceed 64 KiB.",
      );
      return;
    }
    setRunning(true);
    try {
      const payload = response.parse(
        await api
          .post(`flows/${encodeURIComponent(flowId)}/node-preview`, {
            json: request,
            retry: 0,
          })
          .json<unknown>(),
      );
      setResult({ requestKey, payload });
    } catch (e) {
      setError(
        await extractErrorMessage(
          e,
          vi ? "Không chạy thử được node." : "Could not run the node preview.",
        ),
      );
    } finally {
      setRunning(false);
    }
  }

  return (
    <section className="space-y-3">
      <p className="text-xs leading-relaxed text-slate-300">
        {vi
          ? "Chạy đúng node này bằng dữ liệu thử bạn nhập. Không lưu bản nháp, không chạy node khác và không dùng thông tin đăng nhập."
          : "Run only this node with the test data you provide. This does not save the draft, run other nodes, or use credentials."}
      </p>
      <div className="flex items-center justify-between">
        <label
          htmlFor="single-node-input"
          className="text-xs font-semibold text-slate-200"
        >
          {vi ? "Dữ liệu thử (JSON)" : "Test data (JSON)"}
        </label>
        <button
          type="button"
          disabled={running}
          className="min-h-8 text-xs text-z8-300"
          onClick={() => {
            setInputText(sample);
            setError("");
            setResult(undefined);
          }}
        >
          {vi ? "Dùng dữ liệu mẫu" : "Reset sample"}
        </button>
      </div>
      <textarea
        id="single-node-input"
        value={inputText}
        disabled={running}
        onChange={(e) => {
          setInputText(e.target.value);
          setError("");
          setResult(undefined);
        }}
        rows={6}
        spellCheck={false}
        className="w-full rounded-md border border-slate-700 bg-slate-950 p-3 font-mono text-xs text-white focus-visible:outline focus-visible:outline-z8-400"
      />
      <button
        type="button"
        disabled={running}
        onClick={() => void execute()}
        className="flex min-h-10 w-full items-center justify-center gap-2 rounded-md bg-emerald-300 px-3 text-sm font-semibold text-slate-950 hover:bg-emerald-200 focus-visible:outline focus-visible:outline-z8-400 disabled:opacity-60"
      >
        <Play size={15} aria-hidden="true" />
        {running
          ? vi
            ? "Đang chạy…"
            : "Running…"
          : vi
            ? "Chạy riêng node này"
            : "Run this node only"}
      </button>
      {error && (
        <p role="alert" className="text-sm text-rose-300">
          {error}
        </p>
      )}
      {current && (
        <div className="space-y-2">
          <output className="block text-sm font-semibold text-slate-100">
            {vi
              ? `Kết quả thử: ${current.total} mục`
              : `Test result: ${current.total} item(s)`}
          </output>
          {current.truncated && (
            <p className="text-xs text-amber-200">
              {vi
                ? "Chỉ hiển thị phần đầu vì kết quả vượt giới hạn xem thử."
                : "Only the first portion fits within the preview limits."}
            </p>
          )}
          <ol className="space-y-2">
            {current.results.map(({ id, port, value }) => (
              <li
                key={id}
                className="overflow-hidden rounded-md border border-slate-700"
              >
                <div
                  className={`border-b border-slate-700 px-3 py-1.5 font-mono text-xs ${port === "error" ? "text-rose-300" : "text-emerald-300"}`}
                >
                  {vi ? "Cổng" : "Port"}: {port}
                </div>
                <pre className="max-h-64 overflow-auto bg-slate-950 p-3 text-xs leading-relaxed text-slate-200">
                  {JSON.stringify(value, null, 2)}
                </pre>
              </li>
            ))}
          </ol>
        </div>
      )}
    </section>
  );
}
