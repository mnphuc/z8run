import {
  AI_PROVIDERS,
  type AiProvider,
  type AiSettings,
  aiSettingsApi,
  buildAiSettingsUpdate,
} from "@/api/aiSettings";
import { useLocale } from "@/i18n";
import { LocaleSwitch } from "@/i18n/LocaleSwitch";
import { ArrowLeft, Sparkles } from "lucide-react";
import { type FormEvent, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { useAiSettings } from "./useAiSettings";

const inputClass =
  "mt-1 block min-h-10 w-full rounded-lg border border-slate-700 bg-slate-950 px-3 text-sm text-slate-100 outline-none focus-visible:border-z8-400";
const secondary =
  "min-h-10 rounded-lg border border-slate-700 px-3 text-sm font-medium text-slate-200 hover:bg-slate-800 focus-visible:outline focus-visible:outline-z8-400 disabled:opacity-50";
const primary =
  "min-h-10 rounded-lg bg-z8-600 px-4 text-sm font-semibold text-white hover:bg-z8-500 focus-visible:outline focus-visible:outline-z8-400 disabled:opacity-50";

export function AiSettingsPage() {
  const vi = useLocale() === "vi";
  const t = (en: string, vietnamese: string) => (vi ? vietnamese : en);
  const { state, reload } = useAiSettings();

  return (
    <div className="min-h-screen bg-slate-950 text-slate-100">
      <header className="border-b border-slate-800">
        <div className="mx-auto flex max-w-3xl flex-wrap items-center justify-between gap-3 px-4 py-4 sm:px-6">
          <Link
            to="/"
            className="inline-flex items-center gap-2 rounded text-sm text-slate-300 hover:text-white focus-visible:outline focus-visible:outline-z8-400"
          >
            <ArrowLeft size={16} aria-hidden="true" />
            {t("Workflows", "Quy trình")}
          </Link>
          <LocaleSwitch />
        </div>
      </header>
      <main className="mx-auto max-w-3xl px-4 py-7 sm:px-6 sm:py-10">
        <h1 className="flex items-center gap-3 text-2xl font-semibold tracking-tight">
          <Sparkles size={22} aria-hidden="true" className="text-z8-300" />
          {t("AI settings", "Cài đặt AI")}
        </h1>
        <p className="mt-2 max-w-xl text-sm leading-6 text-slate-300">
          {t(
            "Choose the model that drafts or repairs workflows for your account. This does not change AI nodes that run inside a workflow.",
            "Chọn mô hình để tạo bản nháp hoặc đề xuất sửa quy trình cho tài khoản của bạn. Cài đặt này không thay đổi các node AI chạy bên trong quy trình.",
          )}
        </p>
        {state.status === "loading" && (
          <output className="block mt-6 text-sm text-slate-400">
            {t("Loading settings…", "Đang tải cài đặt…")}
          </output>
        )}
        {state.status === "error" && (
          <div className="mt-6 rounded-lg border border-slate-700 p-4">
            <p role="alert" className="mb-3 text-sm text-red-300">
              {t(
                "Could not load your AI settings.",
                "Không tải được cài đặt AI của bạn.",
              )}
            </p>
            <button type="button" className={secondary} onClick={reload}>
              {t("Try again", "Thử lại")}
            </button>
          </div>
        )}
        {state.status === "loaded" && (
          <AiSettingsForm initial={state.settings} />
        )}
      </main>
    </div>
  );
}

function AiSettingsForm({ initial }: { initial: AiSettings }) {
  const vi = useLocale() === "vi";
  const t = (en: string, vietnamese: string) => (vi ? vietnamese : en);
  const [saved, setSaved] = useState(initial);
  const [provider, setProvider] = useState<AiProvider>(
    initial.configured ? initial.provider : "openai",
  );
  const [model, setModel] = useState(initial.configured ? initial.model : "");
  const [key, setKey] = useState("");
  const [pending, setPending] = useState<"save" | "test" | "remove">();
  const locked = useRef(false);
  const [notice, setNotice] = useState<"saved" | "tested" | "removed">();
  const [error, setError] = useState<"save" | "test" | "remove">();
  const [confirmRemove, setConfirmRemove] = useState(false);
  const keepKey = saved.configured && saved.provider === provider;
  const changed =
    !saved.configured ||
    !keepKey ||
    saved.model !== model.trim() ||
    !!key.trim();

  const resetMessages = () => {
    setNotice(undefined);
    setError(undefined);
  };
  const perform = async (
    action: NonNullable<typeof pending>,
    work: () => Promise<void>,
  ) => {
    if (locked.current) return;
    locked.current = true;
    setPending(action);
    resetMessages();
    try {
      await work();
    } catch {
      // Never render a provider or server response that could echo a submitted key.
      setError(action);
    } finally {
      locked.current = false;
      setPending(undefined);
    }
  };
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!changed || !model.trim() || (!keepKey && !key.trim())) return;
    void perform("save", async () => {
      const result = await aiSettingsApi.save(
        buildAiSettingsUpdate(provider, model, key),
      );
      if (!result.configured) throw new Error("AI settings were not saved");
      setSaved(result);
      setProvider(result.provider);
      setModel(result.model);
      setKey("");
      setNotice("saved");
    });
  };

  return (
    <section className="mt-6 rounded-xl border border-slate-800 bg-slate-900/70">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-800 px-4 py-3 sm:px-5">
        <h2 className="text-sm font-semibold">
          {t("Workflow drafting model", "Mô hình tạo bản nháp")}
        </h2>
        <span
          className={`text-xs ${saved.configured ? "text-z8-300" : "text-slate-400"}`}
        >
          {saved.configured
            ? t("Configured", "Đã cài đặt")
            : t("Not configured", "Chưa cài đặt")}
        </span>
      </div>
      <form className="space-y-4 p-4 sm:p-5" onSubmit={save} autoComplete="off">
        <fieldset className="space-y-4" disabled={!!pending || confirmRemove}>
          <div className="grid gap-4 sm:grid-cols-[minmax(0,1fr)_minmax(0,2fr)]">
            <div className="min-w-0 text-sm font-medium">
              <label htmlFor="ai-provider">
                {t("Provider", "Nhà cung cấp")}
              </label>
              <select
                id="ai-provider"
                value={provider}
                className={inputClass}
                onChange={(event) => {
                  setProvider(event.target.value as AiProvider);
                  setModel("");
                  setKey("");
                  resetMessages();
                }}
              >
                {Object.entries(AI_PROVIDERS).map(([id, name]) => (
                  <option key={id} value={id}>
                    {name}
                  </option>
                ))}
              </select>
            </div>
            <label className="min-w-0 text-sm font-medium">
              {t("Model ID", "Mã mô hình")}
              <input
                type="text"
                className={inputClass}
                value={model}
                maxLength={128}
                required
                onChange={(event) => {
                  setModel(event.target.value);
                  resetMessages();
                }}
              />
            </label>
          </div>
          <label className="block text-sm font-medium">
            {t("API key", "Khóa API")}
            <input
              className={inputClass}
              type="password"
              autoComplete="new-password"
              spellCheck={false}
              required={!keepKey}
              value={key}
              maxLength={4096}
              aria-describedby="ai-key-note"
              onChange={(event) => {
                setKey(event.target.value);
                resetMessages();
              }}
            />
          </label>
          <p className="text-xs leading-5 text-slate-400" id="ai-key-note">
            {keepKey
              ? t(
                  "Leave blank to keep your current key. A saved key cannot be displayed.",
                  "Để trống để giữ khóa hiện tại. Khóa đã lưu không thể hiển thị lại.",
                )
              : t(
                  "Use a key from your own provider account. Other z8run accounts cannot use it.",
                  "Dùng khóa từ tài khoản của bạn tại nhà cung cấp. Các tài khoản z8run khác không thể dùng khóa này.",
                )}
          </p>
        </fieldset>
        <div className="flex flex-wrap items-center gap-2">
          <button
            className={primary}
            type="submit"
            disabled={
              !!pending ||
              confirmRemove ||
              !changed ||
              !model.trim() ||
              (!keepKey && !key.trim())
            }
          >
            {pending === "save"
              ? t("Saving…", "Đang lưu…")
              : t("Save settings", "Lưu cài đặt")}
          </button>
          {saved.configured && (
            <button
              className={secondary}
              type="button"
              disabled={!!pending || changed || confirmRemove}
              onClick={() =>
                void perform("test", async () => {
                  await aiSettingsApi.test();
                  setNotice("tested");
                })
              }
            >
              {pending === "test"
                ? t("Testing…", "Đang kiểm tra…")
                : t("Test connection", "Kiểm tra kết nối")}
            </button>
          )}
        </div>
        {saved.configured && (
          <p className="text-xs text-slate-400">
            {t(
              "Testing sends a small sample prompt to your saved model and may incur a charge. No workflow data is sent.",
              "Kiểm tra gửi một yêu cầu mẫu ngắn đến mô hình đã lưu và có thể phát sinh phí. Không gửi dữ liệu quy trình.",
            )}
          </p>
        )}
        {notice && (
          <output className="block text-sm text-z8-300">
            {notice === "saved"
              ? t("AI settings saved.", "Đã lưu cài đặt AI.")
              : notice === "tested"
                ? t("Connection works.", "Kết nối thành công.")
                : t("AI settings removed.", "Đã xóa cài đặt AI.")}
          </output>
        )}
        {error && (
          <p role="alert" className="text-sm text-red-300">
            {error === "save"
              ? t(
                  "Could not save settings. Check the model and API key, then try again.",
                  "Không lưu được cài đặt. Hãy kiểm tra mô hình và khóa API rồi thử lại.",
                )
              : error === "test"
                ? t(
                    "The model did not respond as expected. Check the model ID, API key and provider quota.",
                    "Mô hình không phản hồi như mong đợi. Hãy kiểm tra mã mô hình, khóa API và hạn mức của nhà cung cấp.",
                  )
                : t(
                    "Could not remove AI settings.",
                    "Không xóa được cài đặt AI.",
                  )}
          </p>
        )}
      </form>
      {saved.configured && (
        <div className="border-t border-slate-800 px-4 py-3 sm:px-5">
          {confirmRemove ? (
            <div className="space-y-2">
              <output className="text-sm">
                {t(
                  "Remove your saved model and API key? AI drafting will stop for this account.",
                  "Xóa mô hình và khóa API đã lưu? Tài khoản này sẽ không dùng được tính năng tạo bản nháp AI.",
                )}
              </output>
              <div className="flex flex-wrap gap-2">
                <button
                  className={secondary}
                  type="button"
                  disabled={!!pending}
                  onClick={() => setConfirmRemove(false)}
                >
                  {t("Cancel", "Hủy")}
                </button>
                <button
                  className={secondary}
                  type="button"
                  disabled={!!pending}
                  onClick={() =>
                    void perform("remove", async () => {
                      await aiSettingsApi.remove();
                      setSaved({ configured: false });
                      setProvider("openai");
                      setModel("");
                      setKey("");
                      setConfirmRemove(false);
                      setNotice("removed");
                    })
                  }
                >
                  {t("Remove model and key", "Xóa mô hình và khóa")}
                </button>
              </div>
            </div>
          ) : (
            <button
              type="button"
              disabled={!!pending}
              className="min-h-9 rounded text-sm text-red-300 hover:text-red-200 focus-visible:outline focus-visible:outline-red-400"
              onClick={() => setConfirmRemove(true)}
            >
              {t("Remove AI settings", "Xóa cài đặt AI")}
            </button>
          )}
        </div>
      )}
    </section>
  );
}
