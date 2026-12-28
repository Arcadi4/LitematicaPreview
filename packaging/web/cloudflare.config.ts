// cf deploy ../../target/web reads CLOUDFLARE_ACCOUNT_ID from the environment.
// No entrypoint: worker.js is the browser's mesh worker, not server code.
export default {
  worker: {
    name: "litematica-preview",
    compatibilityDate: "2026-12-28",
    domains: ["litematica.arcadia.moe"],
    workersDev: false,
    previewUrls: false,
  },
};
