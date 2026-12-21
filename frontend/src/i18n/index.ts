import { useSyncExternalStore } from "react";

export type Locale = "vi" | "en";
const storageKey = "z8run.language";

export function resolveLocale(
  saved: string | null,
  preferred: readonly string[],
): Locale {
  if (saved === "vi" || saved === "en") return saved;
  const supported = preferred
    .map((language) => language.toLowerCase().split("-")[0])
    .find((language) => language === "vi" || language === "en");
  return supported === "vi" ? "vi" : "en";
}

function readSaved(): string | null {
  try {
    return globalThis.localStorage?.getItem(storageKey) ?? null;
  } catch {
    // Preferences still work for this tab if storage is blocked.
    return null;
  }
}

let current = resolveLocale(readSaved(), globalThis.navigator?.languages ?? []);
const listeners = new Set<() => void>();

function syncDocument() {
  if (typeof document !== "undefined") document.documentElement.lang = current;
}

function apply(next: Locale) {
  if (next === current) return;
  current = next;
  syncDocument();
  for (const listener of listeners) listener();
}

syncDocument();

if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === storageKey || event.key === null) {
      apply(resolveLocale(readSaved(), navigator.languages));
    }
  });
}

export function setLocale(next: Locale) {
  if (next !== "vi" && next !== "en") return;
  try {
    globalThis.localStorage?.setItem(storageKey, next);
  } catch {
    // A browser may block persistent storage while allowing use of the app.
  }
  apply(next);
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useLocale(): Locale {
  return useSyncExternalStore(
    subscribe,
    () => current,
    () => "en",
  );
}

export function languageTag(locale: Locale): "vi-VN" | "en-US" {
  return locale === "vi" ? "vi-VN" : "en-US";
}
