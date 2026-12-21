import { z } from "zod";
import { api } from "./client";

export const AI_PROVIDERS = {
  openai: "OpenAI",
  groq: "Groq",
  deepseek: "DeepSeek",
} as const;

const ProviderSchema = z.enum(["openai", "groq", "deepseek"]);
export type AiProvider = z.infer<typeof ProviderSchema>;

const SettingsSchema = z.discriminatedUnion("configured", [
  z.object({ configured: z.literal(false) }),
  z.object({
    configured: z.literal(true),
    provider: ProviderSchema,
    model: z.string().min(1).max(128),
  }),
]);
export type AiSettings = z.infer<typeof SettingsSchema>;

export function parseAiSettings(value: unknown): AiSettings {
  return SettingsSchema.parse(value);
}

export function buildAiSettingsUpdate(
  provider: AiProvider,
  model: string,
  key: string,
) {
  return {
    provider,
    model: model.trim(),
    ...(key.trim() ? { api_key: key.trim() } : {}),
  };
}

const path = "settings/ai";

export const aiSettingsApi = {
  get: (signal: AbortSignal) =>
    api
      .get(path, { signal, retry: 0, cache: "no-store" })
      .json<unknown>()
      .then(parseAiSettings),
  save: (json: ReturnType<typeof buildAiSettingsUpdate>) =>
    api.put(path, { json, retry: 0 }).json<unknown>().then(parseAiSettings),
  remove: () => api.delete(path, { retry: 0 }),
  test: () =>
    api
      .post(`${path}/test`, { json: {}, retry: 0, timeout: 97_000 })
      .json<unknown>()
      .then((data) => z.object({ ok: z.literal(true) }).parse(data)),
};
