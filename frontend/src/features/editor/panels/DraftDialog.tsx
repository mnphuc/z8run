import { AI_PROVIDERS } from "@/api/aiSettings";
import { type DraftPreview, draftApi } from "@/api/drafts";
import { flowsApi } from "@/api/flows";
import { useAiSettings } from "@/features/ai-settings/useAiSettings";
import { useLocale } from "@/i18n";
import { extractErrorMessage } from "@/lib/extractError";
import { useFlowStore } from "@/stores/flowStore";
import * as Dialog from "@radix-ui/react-dialog";
import { Sparkles } from "lucide-react";
import { useRef, useState } from "react";
import { Link } from "react-router-dom";
import { buildDraftReview } from "./draftReview";

type ReviewedPreview = DraftPreview & {
  summary: ReturnType<typeof buildDraftReview>;
};

export function DraftDialog({ flowId }: { flowId: string }) {
  const locale = useLocale();
  const l = (en: string, vi: string) => (locale === "vi" ? vi : en);
  const [open, setOpen] = useState(false);
  const { state: aiState, reload: reloadAi } = useAiSettings(open);
  const settings =
    aiState.status === "loaded" && aiState.settings.configured
      ? aiState.settings
      : undefined;
  const [instruction, setInstruction] = useState("");
  const [intent, setIntent] = useState<"create" | "repair">("create");
  const [consent, setConsent] = useState(false);
  const [confirmed, setConfirmed] = useState(false);
  const [preview, setPreview] = useState<ReviewedPreview>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState<"generate" | "apply">();
  const locked = useRef(false);
  const blocked = useFlowStore(
    (state) => state.flowId !== flowId || state.dirty || state.saving,
  );
  const bytes = new TextEncoder().encode(instruction.trim()).length;
  const mayEdit = () => {
    const state = useFlowStore.getState();
    return state.flowId === flowId && !state.dirty && !state.saving;
  };

  const generate = async () => {
    if (
      locked.current ||
      !settings ||
      !mayEdit() ||
      !consent ||
      bytes < 1 ||
      bytes > 2000
    )
      return;
    locked.current = true;
    setBusy("generate");
    setError("");
    setPreview(undefined);
    setConfirmed(false);
    try {
      const saved = await flowsApi.get(flowId);
      if (!mayEdit())
        throw new Error(
          l(
            "Save your local changes before requesting a draft.",
            "Hãy lưu các thay đổi trước khi yêu cầu tạo bản nháp.",
          ),
        );
      const result = await draftApi.generate(flowId, {
        base_updated_at: saved.updated_at,
        instruction: instruction.trim(),
        intent,
        allow_model_request: true,
      });
      if (result.base_updated_at !== saved.updated_at) {
        throw new Error(
          l(
            "The proposal does not match the saved workflow revision.",
            "Đề xuất không khớp phiên bản workflow đã lưu.",
          ),
        );
      }
      setPreview({ ...result, summary: buildDraftReview(saved, result) });
    } catch (err) {
      setError(
        await extractErrorMessage(
          err,
          l("Could not generate the draft.", "Không tạo được bản nháp."),
        ),
      );
    } finally {
      locked.current = false;
      setBusy(undefined);
    }
  };

  const apply = async () => {
    if (locked.current || !mayEdit() || !preview || !confirmed) return;
    locked.current = true;
    setBusy("apply");
    setError("");
    try {
      await draftApi.apply(flowId, preview, confirmed);
      // Reload the persisted canvas, not the model output. Do not call Start.
      window.location.reload();
    } catch (err) {
      setError(
        await extractErrorMessage(
          err,
          l(
            "Could not save the reviewed draft.",
            "Không lưu được bản nháp đã duyệt.",
          ),
        ),
      );
      if ((err as { response?: Response })?.response?.status === 409) {
        setPreview(undefined);
      }
      locked.current = false;
      setBusy(undefined);
      setConfirmed(false);
    }
  };

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(value) => {
        if (locked.current) return;
        setOpen(value);
        if (!value) {
          setInstruction("");
          setIntent("create");
          setConsent(false);
          setConfirmed(false);
          setPreview(undefined);
          setError("");
        }
      }}
    >
      <Dialog.Trigger asChild>
        <button
          type="button"
          className="inline-flex min-h-9 items-center gap-1.5 rounded-lg border border-violet-700 bg-violet-950/50 px-2.5 py-1.5 text-xs font-medium text-violet-200 hover:bg-violet-900/60 focus-visible:outline focus-visible:outline-2 focus-visible:outline-violet-400 disabled:opacity-50"
          disabled={blocked}
          title={
            blocked
              ? l(
                  "Save the current workflow before using AI drafts",
                  "Hãy lưu workflow hiện tại trước khi dùng bản nháp AI",
                )
              : undefined
          }
        >
          <Sparkles size={14} aria-hidden="true" />
          <span>{l("AI draft", "Bản nháp AI")}</span>
        </button>
      </Dialog.Trigger>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-40 bg-black/60" />
        <Dialog.Content
          className="fixed left-1/2 top-1/2 z-50 max-h-[85vh] w-[min(92vw,42rem)] -translate-x-1/2 -translate-y-1/2 overflow-auto rounded-lg bg-slate-950 p-5 text-slate-100 shadow-xl"
          onEscapeKeyDown={(event) => {
            if (locked.current) event.preventDefault();
          }}
          onPointerDownOutside={(event) => event.preventDefault()}
        >
          <Dialog.Title className="text-lg font-semibold">
            {l("AI workflow draft", "Bản nháp workflow bằng AI")}
          </Dialog.Title>
          <Dialog.Description className="my-2 text-sm">
            {l(
              "Preview a replacement for your saved canvas. Saving it won’t run the workflow or update any published webhook.",
              "Xem trước bản thay thế cho workflow đã lưu. Lưu bản nháp không chạy workflow và không cập nhật webhook đã xuất bản.",
            )}
          </Dialog.Description>
          {aiState.status === "loading" && (
            <output className="block my-3 text-sm text-slate-400">
              {l(
                "Checking your AI settings…",
                "Đang kiểm tra cài đặt AI của bạn…",
              )}
            </output>
          )}
          {aiState.status === "error" && (
            <div className="my-3 rounded-lg border border-slate-700 p-3">
              <p role="alert" className="text-sm text-red-300">
                {l(
                  "Could not load your AI settings.",
                  "Không tải được cài đặt AI của bạn.",
                )}
              </p>
              <button
                type="button"
                onClick={reloadAi}
                className="mt-2 rounded border px-3 py-1 text-sm"
              >
                {l("Try again", "Thử lại")}
              </button>
            </div>
          )}
          {aiState.status === "loaded" && !settings && (
            <div className="my-3 rounded-lg border border-slate-700 p-3">
              <p className="text-sm text-slate-300">
                {l(
                  "Set up your own model and API key before generating a draft. No shared key is used.",
                  "Cài mô hình và khóa API riêng trước khi tạo bản nháp. Tính năng này không dùng khóa chung.",
                )}
              </p>
              <Link
                to="/settings/ai"
                className="mt-2 inline-flex min-h-9 items-center rounded-lg bg-z8-600 px-3 text-sm font-semibold text-white hover:bg-z8-500 focus-visible:outline focus-visible:outline-z8-400"
              >
                {l("Open AI settings", "Mở cài đặt AI")}
              </Link>
            </div>
          )}
          {settings && (
            <>
              <div className="mt-3 flex flex-wrap items-baseline gap-x-3 gap-y-1 rounded-lg border border-slate-800 p-3 text-xs">
                <span className="min-w-0 break-all text-slate-300">
                  {AI_PROVIDERS[settings.provider]} · {settings.model}
                </span>
                <Link
                  to="/settings/ai"
                  className="text-z8-300 underline underline-offset-2"
                >
                  {l("AI settings", "Cài đặt AI")}
                </Link>
              </div>
              <label className="block pt-2 text-sm">
                {l("Draft mode", "Chế độ tạo nháp")}
                <select
                  className="ml-2 rounded bg-slate-800 p-1"
                  value={intent}
                  disabled={!!busy}
                  onChange={(event) => {
                    setIntent(
                      event.target.value === "repair" ? "repair" : "create",
                    );
                    setPreview(undefined);
                    setConfirmed(false);
                  }}
                >
                  <option value="create">
                    {l("Create a replacement", "Dựng workflow thay thế")}
                  </option>
                  <option value="repair">
                    {l("Propose a repair", "Đề xuất cách sửa lỗi")}
                  </option>
                </select>
              </label>
              <label className="mt-3 block text-sm">
                {l("Instructions", "Yêu cầu")}
                <textarea
                  className="mt-1 w-full rounded bg-slate-800 p-2"
                  rows={3}
                  value={instruction}
                  disabled={!!busy}
                  onChange={(event) => {
                    setInstruction(event.target.value);
                    setPreview(undefined);
                    setConfirmed(false);
                  }}
                />
              </label>
              <p className="mt-1 text-xs text-slate-400">
                {l(
                  "Example: start with a small sample order list, keep rows where status is exactly “paid”, then return the result as JSON text.",
                  "Ví dụ: dùng một danh sách đơn hàng mẫu, chỉ giữ các mục có trạng thái đúng bằng “paid”, rồi trả kết quả dạng JSON.",
                )}
              </p>
              <p className="text-xs">
                {bytes} / 2000 {l("bytes", "byte")}
              </p>
              <label className="my-3 flex gap-2 text-sm">
                <input
                  type="checkbox"
                  disabled={!!busy}
                  checked={consent}
                  onChange={(event) => setConsent(event.target.checked)}
                />
                <span>
                  {l(
                    "Send these instructions to the configured model. Charges may apply. Don’t include secrets or customer data.",
                    "Gửi yêu cầu này đến mô hình AI đã cấu hình. Có thể phát sinh phí. Không nhập thông tin bí mật hoặc dữ liệu khách hàng.",
                  )}
                </span>
              </label>
              <button
                type="button"
                className="rounded border px-3 py-1"
                disabled={
                  !!busy || blocked || !consent || !bytes || bytes > 2000
                }
                onClick={() => void generate()}
              >
                {busy === "generate"
                  ? l("Generating…", "Đang tạo…")
                  : l("Generate preview", "Tạo bản xem trước")}
              </button>

              {preview && (
                <section
                  aria-label={l("Proposed changes", "Thay đổi được đề xuất")}
                  className="mt-4 border-t pt-3"
                >
                  <h3 className="font-semibold">
                    {l(
                      "Review proposed changes",
                      "Xem các thay đổi được đề xuất",
                    )}
                  </h3>
                  <ul className="my-2 text-sm">
                    <li>
                      {l("Added nodes:", "Node thêm mới:")}{" "}
                      {preview.summary.addedNodes.join(", ") ||
                        l("None", "Không có")}
                    </li>
                    <li>
                      {l("Updated nodes:", "Node chỉnh sửa:")}{" "}
                      {preview.summary.updatedNodes.join(", ") ||
                        l("None", "Không có")}
                    </li>
                    <li>
                      {l("Removed nodes:", "Node bị xóa:")}{" "}
                      {preview.summary.removedNodes.join(", ") ||
                        l("None", "Không có")}
                    </li>
                    <li>
                      {l(
                        `Connections: ${preview.changes.added_edges} added, ${preview.changes.removed_edges} removed`,
                        `Kết nối: thêm ${preview.changes.added_edges}, xóa ${preview.changes.removed_edges}`,
                      )}
                    </li>
                  </ul>
                  {(preview.summary.addedEdges.length > 0 ||
                    preview.summary.removedEdges.length > 0) && (
                    <details className="my-2 text-sm" open>
                      <summary className="cursor-pointer">
                        {l("Changed connections", "Kết nối thay đổi")}
                      </summary>
                      <ul className="ml-4 list-disc break-words">
                        {preview.summary.addedEdges.map((edge) => (
                          <li key={`added-${edge}`}>
                            {l("Added:", "Đã thêm:")} {edge}
                          </li>
                        ))}
                        {preview.summary.removedEdges.map((edge) => (
                          <li key={`removed-${edge}`}>
                            {l("Removed:", "Đã xóa:")} {edge}
                          </li>
                        ))}
                      </ul>
                      {preview.changes.removed_edges >
                        preview.summary.removedEdges.length && (
                        <p>
                          {l(
                            `Showing ${preview.summary.removedEdges.length} of ${preview.changes.removed_edges} removed connections.`,
                            `Đang hiện ${preview.summary.removedEdges.length} trong số ${preview.changes.removed_edges} kết nối đã xóa.`,
                          )}
                        </p>
                      )}
                    </details>
                  )}
                  <pre className="max-h-56 overflow-auto whitespace-pre-wrap rounded bg-slate-900 p-2 text-xs">
                    {JSON.stringify(preview.proposal, null, 2)}
                  </pre>
                  <label className="my-3 flex gap-2 text-sm">
                    <input
                      type="checkbox"
                      disabled={!!busy}
                      checked={confirmed}
                      onChange={(event) => setConfirmed(event.target.checked)}
                    />
                    {l(
                      "I reviewed this draft and want to replace the saved canvas.",
                      "Tôi đã xem bản nháp và đồng ý thay thế workflow đã lưu.",
                    )}
                  </label>
                  <button
                    type="button"
                    className="rounded border px-3 py-1"
                    disabled={!!busy || blocked || !confirmed}
                    onClick={() => void apply()}
                  >
                    {busy === "apply"
                      ? l("Saving…", "Đang lưu…")
                      : l("Save reviewed draft", "Lưu bản nháp đã duyệt")}
                  </button>
                </section>
              )}
            </>
          )}
          {error && (
            <p className="mt-3 text-sm text-red-300" role="alert">
              {error}
            </p>
          )}
          <Dialog.Close asChild>
            <button
              type="button"
              className="mt-4 block rounded border px-3 py-1"
              disabled={!!busy}
            >
              {l("Close", "Đóng")}
            </button>
          </Dialog.Close>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
