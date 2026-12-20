import { type DraftPreview, draftApi } from "@/api/drafts";
import { flowsApi } from "@/api/flows";
import { extractErrorMessage } from "@/lib/extractError";
import { useFlowStore } from "@/stores/flowStore";
import * as Dialog from "@radix-ui/react-dialog";
import { useRef, useState } from "react";
import { buildDraftReview } from "./draftReview";

type ReviewedPreview = DraftPreview & {
  summary: ReturnType<typeof buildDraftReview>;
};

export function DraftDialog({ flowId }: { flowId: string }) {
  const [open, setOpen] = useState(false);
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
    if (locked.current || !mayEdit() || !consent || bytes < 1 || bytes > 2000)
      return;
    locked.current = true;
    setBusy("generate");
    setError("");
    setPreview(undefined);
    setConfirmed(false);
    try {
      const saved = await flowsApi.get(flowId);
      if (!mayEdit())
        throw new Error("Save your local changes before requesting a draft.");
      const result = await draftApi.generate(flowId, {
        base_updated_at: saved.updated_at,
        instruction: instruction.trim(),
        intent,
        allow_model_request: true,
      });
      if (result.base_updated_at !== saved.updated_at) {
        throw new Error(
          "The proposal does not match the saved workflow revision.",
        );
      }
      setPreview({ ...result, summary: buildDraftReview(saved, result) });
    } catch (err) {
      setError(await extractErrorMessage(err, "Could not generate the draft."));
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
        await extractErrorMessage(err, "Could not save the reviewed draft."),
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
          className="rounded border px-3 py-1 text-sm"
          disabled={blocked}
          title={
            blocked
              ? "Save the current workflow before using AI drafts"
              : undefined
          }
        >
          AI draft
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
            AI workflow draft
          </Dialog.Title>
          <Dialog.Description className="my-2 text-sm">
            Preview a replacement for your saved canvas. Saving it won’t run the
            workflow or update any published webhook.
          </Dialog.Description>
          <label className="block pt-2 text-sm">
            Draft mode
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
              <option value="create">Create a replacement</option>
              <option value="repair">Propose a repair</option>
            </select>
          </label>
          <label className="mt-3 block text-sm">
            Instructions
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
            Example: start with a small sample order list, keep rows where
            status is exactly “paid”, then return the result as JSON text.
          </p>
          <p className="text-xs">{bytes} / 2000 bytes</p>
          <label className="my-3 flex gap-2 text-sm">
            <input
              type="checkbox"
              disabled={!!busy}
              checked={consent}
              onChange={(event) => setConsent(event.target.checked)}
            />
            <span>
              Send these instructions to the configured model. Charges may
              apply. Don’t include secrets or customer data.
            </span>
          </label>
          <button
            type="button"
            className="rounded border px-3 py-1"
            disabled={!!busy || blocked || !consent || !bytes || bytes > 2000}
            onClick={() => void generate()}
          >
            {busy === "generate" ? "Generating…" : "Generate preview"}
          </button>

          {preview && (
            <section
              aria-label="Proposed changes"
              className="mt-4 border-t pt-3"
            >
              <h3 className="font-semibold">Review proposed changes</h3>
              <ul className="my-2 text-sm">
                <li>
                  Added nodes: {preview.summary.addedNodes.join(", ") || "None"}
                </li>
                <li>
                  Updated nodes:{" "}
                  {preview.summary.updatedNodes.join(", ") || "None"}
                </li>
                <li>
                  Removed nodes:{" "}
                  {preview.summary.removedNodes.join(", ") || "None"}
                </li>
                <li>
                  Connections: {preview.changes.added_edges} added,{" "}
                  {preview.changes.removed_edges} removed
                </li>
              </ul>
              {(preview.summary.addedEdges.length > 0 ||
                preview.summary.removedEdges.length > 0) && (
                <details className="my-2 text-sm" open>
                  <summary className="cursor-pointer">
                    Changed connections
                  </summary>
                  <ul className="ml-4 list-disc break-words">
                    {preview.summary.addedEdges.map((edge) => (
                      <li key={`added-${edge}`}>Added: {edge}</li>
                    ))}
                    {preview.summary.removedEdges.map((edge) => (
                      <li key={`removed-${edge}`}>Removed: {edge}</li>
                    ))}
                  </ul>
                  {preview.changes.removed_edges >
                    preview.summary.removedEdges.length && (
                    <p>
                      Showing {preview.summary.removedEdges.length} of{" "}
                      {preview.changes.removed_edges} removed connections.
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
                I reviewed this draft and want to replace the saved canvas.
              </label>
              <button
                type="button"
                className="rounded border px-3 py-1"
                disabled={!!busy || blocked || !confirmed}
                onClick={() => void apply()}
              >
                {busy === "apply" ? "Saving…" : "Save reviewed draft"}
              </button>
            </section>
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
              Close
            </button>
          </Dialog.Close>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
