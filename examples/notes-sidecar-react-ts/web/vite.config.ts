import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// /api goes to the Express backend (run `npm run start:advanced` in ../server)
export default defineConfig({
  plugins: [react()],
  server: { proxy: { "/api": "http://127.0.0.1:3000" } },
});
