import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  server: {
    port: 1422,
    strictPort: true,
    proxy: { "/quantum": { target: "http://127.0.0.1:2025", changeOrigin: false, rewrite: path => path.replace(/^\/quantum/, "") } },
  },
});
