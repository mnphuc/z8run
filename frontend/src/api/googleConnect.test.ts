import { expect, it } from "vitest";
import { googleConsentUrl } from "./googleConnect";

it("only navigates to Google's intended OAuth consent origin and endpoint", () => {
  const real =
    "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&state=fixture";
  expect(googleConsentUrl(real)).toBe(real);
  for (const candidate of [
    "https://accounts.google.com.example.test/o/oauth2/v2/auth",
    "https://accounts.google.com/other?response_type=code",
    real.replace("https://", "http://"),
    `${real}&access_token=fixture`,
    `${real}&client_secret=fixture`,
  ]) {
    expect(googleConsentUrl(candidate)).toBeUndefined();
  }
});
