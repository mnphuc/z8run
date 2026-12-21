import { describe, expect, it } from "vitest";
import { languageTag, resolveLocale } from "./index";

describe("language selection", () => {
  it("prefers a valid saved setting over browser languages", () => {
    expect(resolveLocale("vi", ["en-US"])).toBe("vi");
    expect(resolveLocale("en", ["vi-VN"])).toBe("en");
  });

  it("finds the first supported browser language and falls back to English", () => {
    expect(resolveLocale("invalid", ["fr-FR", "vi-VN", "en-US"])).toBe("vi");
    expect(resolveLocale(null, ["fr-FR", "en-GB", "vi-VN"])).toBe("en");
    expect(resolveLocale(null, ["ja-JP"])).toBe("en");
    expect(resolveLocale(null, [])).toBe("en");
  });

  it("exposes locale tags for dates and relative time", () => {
    expect(languageTag("vi")).toBe("vi-VN");
    expect(languageTag("en")).toBe("en-US");
  });
});
