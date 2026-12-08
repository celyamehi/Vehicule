import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { config as chargerEnv } from "dotenv";
import { z } from "zod";

// .env racine du monorepo (les variables déjà définies ne sont jamais écrasées).
chargerEnv({
  path: resolve(dirname(fileURLToPath(import.meta.url)), "../../../.env"),
  quiet: true,
});

const booleen = z.enum(["true", "false"]).transform((v) => v === "true");

const schema = z.object({
  NODE_ENV: z.enum(["development", "test", "production"]).default("development"),
  API_PORT: z.coerce.number().int().default(4000),
  DATABASE_URL: z.string().min(1),
  REDIS_URL: z.string().default("redis://localhost:6379"),
  JWT_ACCESS_SECRET: z.string().min(8),
  JWT_REFRESH_SECRET: z.string().min(8),
  JWT_ACCESS_TTL: z.string().default("15m"),
  REFRESH_TTL_JOURS: z.coerce.number().int().default(30),
  SMS_PROVIDER: z.enum(["console"]).default("console"),
  /**
   * Connexion par code SMS. Par défaut : active hors production seulement, tant qu'aucun vrai
   * fournisseur SMS n'est branché (le fournisseur « console » n'envoie rien). Décision D45.
   */
  CONNEXION_SMS: booleen.optional(),
  /** E-mails : « console » (journaux) en dev, « smtp » en production (Brevo, Gmail…). */
  EMAIL_PROVIDER: z.enum(["console", "smtp"]).default("console"),
  /** Ex. smtps://identifiant:motdepasse@smtp-relay.brevo.com:465 */
  SMTP_URL: z.string().optional(),
  EMAIL_EXPEDITEUR: z.string().default("Location Béjaïa <no-reply@localhost>"),
  /** Identifiant client OAuth Google (connexion Google désactivée s'il est absent). */
  GOOGLE_CLIENT_ID: z.string().optional(),
  /**
   * Nombre de proxys devant l'API (hébergeur, Cloudflare…) pour lire la vraie adresse IP du
   * visiteur. 0 si l'API est exposée directement.
   */
  TRUST_PROXY: z.coerce.number().int().min(0).default(0),
  S3_ENDPOINT: z.string().default("http://localhost:9000"),
  S3_REGION: z.string().default("us-east-1"),
  S3_BUCKET: z.string().default("lvb"),
  S3_ACCESS_KEY: z.string().min(1),
  S3_SECRET_KEY: z.string().min(1),
  /** Adresse publique du stockage vue par les navigateurs (URL signées). */
  S3_URL_PUBLIQUE: z.string().optional(),
  WEB_ORIGINS: z
    .string()
    .default("http://localhost:3000,http://localhost:3001,http://localhost:3002"),
  /** Tâches planifiées BullMQ (désactivées dans les tests). */
  JOBS_ACTIFS: booleen.default(true),
  OTP_MAX_ENVOIS_PAR_HEURE: z.coerce.number().int().default(5),
  OTP_MAX_ESSAIS: z.coerce.number().int().default(5),
  /** Codes (SMS ou e-mail) demandés par heure depuis une même adresse IP. */
  OTP_MAX_ENVOIS_PAR_IP_HEURE: z.coerce.number().int().default(20),
  /** Développement uniquement : code SMS fixe pour les numéros de test (interdit en production). */
  OTP_CODE_TEST: z
    .string()
    .regex(/^\d{6}$/)
    .optional(),
  OTP_NUMEROS_TEST: z
    .string()
    .default("")
    .transform((v) =>
      v
        .split(",")
        .map((x) => x.trim())
        .filter(Boolean),
    ),
});

export type Config = Omit<z.infer<typeof schema>, "CONNEXION_SMS"> & { CONNEXION_SMS: boolean };

export function lireConfig(env: NodeJS.ProcessEnv = process.env): Config {
  const r = schema.safeParse(env);
  if (!r.success) {
    const champs = r.error.issues.map((i) => i.path.join(".")).join(", ");
    throw new Error(`Configuration invalide (.env) : ${champs}`);
  }
  if (r.data.NODE_ENV === "production" && r.data.OTP_CODE_TEST)
    throw new Error("OTP_CODE_TEST est interdit en production");
  if (r.data.NODE_ENV === "production" && r.data.JWT_ACCESS_SECRET.startsWith("a_changer"))
    throw new Error("JWT_ACCESS_SECRET doit être changé en production");
  if (r.data.NODE_ENV === "production" && r.data.EMAIL_PROVIDER === "console")
    throw new Error(
      "EMAIL_PROVIDER=smtp est obligatoire en production (sinon aucun code n'est envoyé)",
    );
  if (r.data.EMAIL_PROVIDER === "smtp" && !r.data.SMTP_URL)
    throw new Error("SMTP_URL est obligatoire avec EMAIL_PROVIDER=smtp");
  return {
    ...r.data,
    CONNEXION_SMS: r.data.CONNEXION_SMS ?? r.data.NODE_ENV !== "production",
  };
}

export const CONFIG = Symbol("CONFIG");
