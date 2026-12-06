import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// `npm run dev` serves the page and forwards /api to a tidepoold on its default port.
export default defineConfig({
  plugins: [react()],
  server: {
    proxy: { "/api": "http://127.0.0.1:7323" },
  },
});
