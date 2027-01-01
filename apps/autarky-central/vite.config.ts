import react from "@vitejs/plugin-react";
import { defineConfig, loadEnv, type ProxyOptions } from "vite";

const LOCAL_HOSTNAMES = new Set(["localhost", "127.0.0.1"]);

function isOwnLocalOrigin(origin: string | undefined, host: string | undefined): boolean {
  if (!origin || !URL.canParse(origin)) {
    return false;
  }
  const url = new URL(origin);
  return url.host === host && LOCAL_HOSTNAMES.has(url.hostname);
}

function brainProxy(brainUrl: string): Record<string, ProxyOptions> {
  const brain = new URL(brainUrl);
  const token = brain.searchParams.get("token");
  const options: ProxyOptions = {
    target: brain.origin,
    changeOrigin: true,
    ws: true,
    rewrite: (path) =>
      token
        ? `${path}${path.includes("?") ? "&" : "?"}token=${encodeURIComponent(token)}`
        : path,
    configure: (proxy) => {
      proxy.on("proxyReqWs", (proxyReq, req) => {
        if (isOwnLocalOrigin(req.headers.origin, req.headers.host)) {
          proxyReq.setHeader("origin", brain.origin);
        }
      });
    },
  };
  return { "/api": options, "/ws": options };
}

export default defineConfig(({ mode }) => {
  const { AUTARKY_BRAIN_URL } = loadEnv(mode, ".", "AUTARKY_");
  return {
    plugins: [react()],
    server: {
      proxy: AUTARKY_BRAIN_URL ? brainProxy(AUTARKY_BRAIN_URL) : undefined,
    },
    build: {
      outDir: "dist",
      emptyOutDir: true,
    },
  };
});
