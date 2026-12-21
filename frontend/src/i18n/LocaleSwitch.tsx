import { type Locale, setLocale, useLocale } from "./index";

const choices: { id: Locale; label: string }[] = [
  { id: "vi", label: "Tiếng Việt" },
  { id: "en", label: "English" },
];

export function LocaleSwitch({ compact = false }: { compact?: boolean }) {
  const locale = useLocale();
  return (
    <fieldset
      aria-label={locale === "vi" ? "Ngôn ngữ" : "Language"}
      className="inline-flex shrink-0 items-center gap-0.5 rounded-lg border border-slate-700 bg-slate-950/60 p-0.5"
    >
      {choices.map(({ id, label }) => (
        <button
          key={id}
          type="button"
          lang={id}
          aria-label={label}
          aria-pressed={locale === id}
          title={label}
          onClick={() => setLocale(id)}
          className={`rounded-md px-2 py-1 text-[11px] font-semibold leading-5 focus-visible:outline focus-visible:outline-2 focus-visible:outline-z8-400 ${
            locale === id
              ? "bg-z8-400/20 text-z8-200"
              : "text-slate-400 hover:bg-slate-800 hover:text-slate-100"
          }`}
        >
          {compact ? id.toUpperCase() : label}
        </button>
      ))}
    </fieldset>
  );
}
