// Exporte les traductions de @lvb/shared (compilé) en JSON pour l'API Rust.
// Usage : pnpm --filter @lvb/shared build && node services/api-rs/scripts/exporter-traductions.mjs
import { writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ici = dirname(fileURLToPath(import.meta.url));
const racine = resolve(ici, "../../..");
const { MESSAGES } = await import(
  pathToFileURL(resolve(racine, "packages/shared/dist/i18n/index.js")).href
);
// Seules les sections utilisées côté serveur (les textes d'interface restent dans les sites).
const SECTIONS = ["erreurs", "validation", "sms", "email", "notifications", "pdf"];
const sortie = {};
for (const [langue, messages] of Object.entries(MESSAGES)) {
  sortie[langue] = {};
  for (const s of SECTIONS) if (messages[s] !== undefined) sortie[langue][s] = messages[s];
}
writeFileSync(resolve(ici, "../traductions.json"), JSON.stringify(sortie, null, 2) + "\n");
console.log("traductions.json écrit");
