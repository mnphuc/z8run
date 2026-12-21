import type { Config } from "tailwindcss";

export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  darkMode: "class",
  theme: {
    extend: {
      colors: {
        canvas: "#0B1120",
        z8: {
          50: "#eef8f6",
          100: "#dcefe9",
          200: "#b6ded5",
          300: "#94cabe",
          400: "#6db4a7",
          500: "#4b988a",
          600: "#216d62",
          700: "#1a5a51",
          800: "#194a44",
          900: "#193e39",
          950: "#112a27",
        },
      },
      fontFamily: {
        sans: ["Inter", "system-ui", "sans-serif"],
        mono: ["JetBrains Mono", "monospace"],
      },
    },
  },
  plugins: [],
} satisfies Config;
