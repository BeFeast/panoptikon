import type { Config } from "tailwindcss";
import tailwindcssAnimate from "tailwindcss-animate";

const config: Config = {
  darkMode: "class",
  content: [
    "./src/app/**/*.{ts,tsx}",
    "./src/components/**/*.{ts,tsx}",
  ],
  theme: {
    extend: {
      colors: {
        // shadcn CSS-variable colors
        border: "hsl(var(--border))",
        input: "hsl(var(--input))",
        ring: "hsl(var(--ring))",
        background: "hsl(var(--background))",
        foreground: "hsl(var(--foreground))",
        primary: {
          DEFAULT: "hsl(var(--primary))",
          foreground: "hsl(var(--primary-foreground))",
        },
        secondary: {
          DEFAULT: "hsl(var(--secondary))",
          foreground: "hsl(var(--secondary-foreground))",
        },
        destructive: {
          DEFAULT: "hsl(var(--destructive))",
          foreground: "hsl(var(--destructive-foreground))",
        },
        muted: {
          DEFAULT: "hsl(var(--muted))",
          foreground: "hsl(var(--muted-foreground))",
        },
        accent: {
          DEFAULT: "hsl(var(--accent))",
          foreground: "hsl(var(--accent-foreground))",
        },
        popover: {
          DEFAULT: "hsl(var(--popover))",
          foreground: "hsl(var(--popover-foreground))",
        },
        card: {
          DEFAULT: "hsl(var(--card))",
          foreground: "hsl(var(--card-foreground))",
        },
        // Deep dark layered surfaces
        surface: "#334155",
        // Custom Panoptikon status colors (neon accents)
        "status-online": "#10b981",   // emerald-500
        "status-offline": "#f43f5e",  // rose-500
        "status-warning": "#f59e0b",  // amber-500
        "status-inactive": "#6b7280", // gray-500
        // Mesh design tokens (direction: mesh) — cornflower-blue navy palette
        mesh: {
          // Themed through CSS variables (dark default, `html.light` override
          // in globals.css). Solid colours are RGB triplets so opacity
          // modifiers (bg-mesh-surface-2/60) keep working.
          bg: "rgb(var(--mesh-bg) / <alpha-value>)",
          "surface-1": "rgb(var(--mesh-surface-1) / <alpha-value>)",
          "surface-2": "rgb(var(--mesh-surface-2) / <alpha-value>)",
          "surface-3": "rgb(var(--mesh-surface-3) / <alpha-value>)",
          border: "var(--mesh-border)",
          "border-strong": "var(--mesh-border-strong)",
          "border-faint": "var(--mesh-border-faint)",
          text: "rgb(var(--mesh-text) / <alpha-value>)",
          "text-dim": "rgb(var(--mesh-text-dim) / <alpha-value>)",
          "text-mute": "rgb(var(--mesh-text-mute) / <alpha-value>)",
          "text-faint": "rgb(var(--mesh-text-faint) / <alpha-value>)",
          accent: "rgb(var(--mesh-accent) / <alpha-value>)",
          primary: "rgb(var(--mesh-primary) / <alpha-value>)",
          "primary-hover": "#3672f0",
          "primary-press": "#1d4fd7",
          "primary-soft": "var(--mesh-primary-soft)",
          // Status colours (health, diffs, verdicts), darker in the light theme.
          ok: "rgb(var(--mesh-ok) / <alpha-value>)",
          warn: "rgb(var(--mesh-warn) / <alpha-value>)",
          bad: "rgb(var(--mesh-bad) / <alpha-value>)",
        },
      },
      borderRadius: {
        lg: "var(--radius)",
        md: "calc(var(--radius) - 2px)",
        sm: "calc(var(--radius) - 4px)",
      },
      fontFamily: {
        display: ["var(--font-display)", "var(--font-sans)", "sans-serif"],
        sans: ["var(--font-sans)", "system-ui", "sans-serif"],
        mono: ["var(--font-mono)", "monospace"],
      },
      keyframes: {
        "accordion-down": {
          from: { height: "0" },
          to: { height: "var(--radix-accordion-content-height)" },
        },
        "accordion-up": {
          from: { height: "var(--radix-accordion-content-height)" },
          to: { height: "0" },
        },
        shimmer: {
          "100%": { transform: "translateX(100%)" },
        },
        shake: {
          "0%, 100%": { transform: "translateX(0)" },
          "10%, 30%, 50%, 70%, 90%": { transform: "translateX(-2px)" },
          "20%, 40%, 60%, 80%": { transform: "translateX(2px)" },
        },
        "success-glow": {
          "0%": { boxShadow: "0 0 0 0 rgba(16, 185, 129, 0)" },
          "50%": { boxShadow: "0 0 12px 2px rgba(16, 185, 129, 0.3)" },
          "100%": { boxShadow: "0 0 0 0 rgba(16, 185, 129, 0)" },
        },
        "check-scale": {
          "0%": { transform: "scale(0)", opacity: "0" },
          "60%": { transform: "scale(1.15)", opacity: "1" },
          "100%": { transform: "scale(1)", opacity: "1" },
        },
        "fade-in": {
          "0%": { opacity: "0", transform: "translateX(4px)" },
          "100%": { opacity: "1", transform: "translateX(0)" },
        },
      },
      animation: {
        "accordion-down": "accordion-down 0.2s ease-out",
        "accordion-up": "accordion-up 0.2s ease-out",
        shimmer: "shimmer 1.5s linear infinite",
        shake: "shake 0.4s ease-in-out",
        "success-glow": "success-glow 0.8s ease-out",
        "check-scale": "check-scale 0.3s ease-out forwards",
        "fade-in": "fade-in 0.2s ease-out forwards",
      },
    },
  },
  plugins: [tailwindcssAnimate],
};

export default config;
