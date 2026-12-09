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
// Toutes les sections : les PDF et l'export Excel reprennent aussi des libellés d'interface
// (catégories, options, statuts, colonnes).
writeFileSync(resolve(ici, "../traductions.json"), JSON.stringify(MESSAGES, null, 2) + "\n");
console.log("traductions.json écrit");
