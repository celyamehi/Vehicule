import { createHash, createHmac, randomBytes, randomInt, timingSafeEqual } from "node:crypto";
import { Inject, Injectable } from "@nestjs/common";
import { JwtService } from "@nestjs/jwt";
import {
  CODES_PG,
  agences,
  codesOtp,
  infosErreurPg,
  membresAgence,
  sessions,
  utilisateurs,
} from "@lvb/db";
import { type Langue, traduire } from "@lvb/shared";
import { and, desc, eq, gt, isNull, sql } from "drizzle-orm";
import { type Base, InjectBase } from "../base.js";
import { ErreurApi } from "../commun/erreur-api.js";
import { CONFIG, type Config } from "../config.js";
import { FournisseurEmail } from "./email.js";
import { VerificateurGoogle } from "./google.js";
import { FournisseurSms } from "./sms.js";
import type { UtilisateurConnecte } from "./types.js";

const DUREE_OTP_MINUTES = 5;
const sha256 = (v: string) => createHash("sha256").update(v).digest("hex");

/** À qui envoyer le code : un numéro (SMS) ou une adresse e-mail (normalisée en minuscules). */
export type Destinataire = { telephone: string } | { email: string };

export type ReponseConnexion = {
  jetonAcces: string;
  jetonRafraichissement: string;
  utilisateur: Awaited<ReturnType<AuthService["profil"]>>;
};

@Injectable()
export class AuthService {
  constructor(
    @InjectBase() private readonly db: Base,
    @Inject(CONFIG) private readonly config: Config,
    private readonly jwt: JwtService,
    private readonly sms: FournisseurSms,
    private readonly email: FournisseurEmail,
    private readonly google: VerificateurGoogle,
  ) {}

  /** Moyens de connexion proposés par l'écran de connexion. */
  methodes() {
    return {
      email: true,
      sms: this.config.CONNEXION_SMS,
      googleClientId: this.config.GOOGLE_CLIENT_ID ?? null,
    };
  }

  private hacherCode(identifiant: string, code: string) {
    return createHmac("sha256", this.config.JWT_REFRESH_SECRET)
      .update(`${identifiant}:${code}`)
      .digest("hex");
  }

  private identifiant(d: Destinataire) {
    return "telephone" in d ? d.telephone : d.email;
  }

  private filtreDestinataire(d: Destinataire) {
    return "telephone" in d ? eq(codesOtp.telephone, d.telephone) : eq(codesOtp.email, d.email);
  }

  private async compterDepuisUneHeure(filtre: ReturnType<typeof eq>) {
    const [{ n }] = (await this.db
      .select({ n: sql<number>`count(*)::int` })
      .from(codesOtp)
      .where(and(filtre, gt(codesOtp.createdAt, sql`now() - interval '1 hour'`)))) as [
      { n: number },
    ];
    return n;
  }

  /**
   * Envoie un code à 6 chiffres par SMS ou par e-mail. Limité par heure et par destinataire,
   * et par adresse IP pour qu'on ne puisse pas arroser des milliers de numéros ou d'adresses.
   */
  async envoyerCode(d: Destinataire, langue: Langue, ip: string | null) {
    if ("telephone" in d && !this.config.CONNEXION_SMS) throw new ErreurApi("METHODE_INDISPONIBLE");
    const identifiant = this.identifiant(d);
    if (
      (await this.compterDepuisUneHeure(this.filtreDestinataire(d))) >=
      this.config.OTP_MAX_ENVOIS_PAR_HEURE
    )
      throw new ErreurApi("TROP_DE_TENTATIVES");
    if (
      ip &&
      (await this.compterDepuisUneHeure(eq(codesOtp.ip, ip))) >=
        this.config.OTP_MAX_ENVOIS_PAR_IP_HEURE
    )
      throw new ErreurApi("TROP_DE_TENTATIVES");

    // En développement, les comptes de test reçoivent un code fixe (jamais en production).
    const codeTest =
      this.config.NODE_ENV !== "production" &&
      this.config.OTP_CODE_TEST &&
      this.config.OTP_NUMEROS_TEST.includes(identifiant)
        ? this.config.OTP_CODE_TEST
        : null;
    const code = codeTest ?? String(randomInt(0, 1_000_000)).padStart(6, "0");
    await this.db.insert(codesOtp).values({
      ...("telephone" in d ? { telephone: d.telephone } : { email: d.email }),
      ip,
      codeHash: this.hacherCode(identifiant, code),
      expireLe: new Date(Date.now() + DUREE_OTP_MINUTES * 60_000),
    });
    const texte = traduire(langue, "sms.otp", { code });
    if ("telephone" in d) await this.sms.envoyer(d.telephone, texte);
    else await this.email.envoyer(d.email, traduire(langue, "email.sujetCode", { code }), texte);
    return { envoye: true, expireDansSecondes: DUREE_OTP_MINUTES * 60 };
  }

  /** Vérifie le code ; crée le compte au premier passage ; ouvre une session. */
  async verifierCode(
    d: Destinataire,
    code: string,
    langue: Langue,
    appareil?: string,
  ): Promise<ReponseConnexion> {
    if ("telephone" in d && !this.config.CONNEXION_SMS) throw new ErreurApi("METHODE_INDISPONIBLE");
    const identifiant = this.identifiant(d);
    const [otp] = await this.db
      .select()
      .from(codesOtp)
      .where(and(this.filtreDestinataire(d), isNull(codesOtp.utiliseLe)))
      .orderBy(desc(codesOtp.createdAt))
      .limit(1);
    if (!otp) throw new ErreurApi("OTP_INVALIDE");
    if (otp.essais >= this.config.OTP_MAX_ESSAIS) throw new ErreurApi("TROP_DE_TENTATIVES");
    if (otp.expireLe.getTime() < Date.now()) throw new ErreurApi("OTP_EXPIRE");

    const attendu = Buffer.from(otp.codeHash, "hex");
    const recu = Buffer.from(this.hacherCode(identifiant, code), "hex");
    if (attendu.length !== recu.length || !timingSafeEqual(attendu, recu)) {
      await this.db
        .update(codesOtp)
        .set({ essais: sql`${codesOtp.essais} + 1` })
        .where(eq(codesOtp.id, otp.id));
      throw new ErreurApi("OTP_INVALIDE");
    }
    // Usage unique, même en cas de double envoi simultané.
    const consomme = await this.db
      .update(codesOtp)
      .set({ utiliseLe: new Date() })
      .where(and(eq(codesOtp.id, otp.id), isNull(codesOtp.utiliseLe)))
      .returning({ id: codesOtp.id });
    if (consomme.length === 0) throw new ErreurApi("OTP_INVALIDE");

    const utilisateur =
      "telephone" in d
        ? (
            await this.db
              .insert(utilisateurs)
              .values({ telephone: d.telephone, langue })
              .onConflictDoUpdate({
                target: utilisateurs.telephone,
                set: { updatedAt: new Date() },
              })
              .returning()
          )[0]!
        : await this.trouverOuCreerParEmail(d.email, { langue });
    if (utilisateur.statut !== "actif") throw new ErreurApi("ACCES_REFUSE");
    return this.ouvrirSession(utilisateur.id, appareil);
  }

  /** Connexion avec un compte Google (jeton d'identité vérifié côté serveur). */
  async connexionGoogle(
    credential: string,
    langue: Langue,
    appareil?: string,
  ): Promise<ReponseConnexion> {
    if (!this.config.GOOGLE_CLIENT_ID) throw new ErreurApi("METHODE_INDISPONIBLE");
    const g = await this.google.verifier(credential);
    let [u] = await this.db.select().from(utilisateurs).where(eq(utilisateurs.googleSub, g.sub));
    if (!u && g.email && g.emailVerifie) {
      // Même personne que le compte ouvert avec cet e-mail (vérifié par Google) : on les relie.
      u = await this.trouverOuCreerParEmail(g.email, {
        langue,
        prenom: g.prenom,
        nom: g.nom,
      });
      if (u.googleSub && u.googleSub !== g.sub) throw new ErreurApi("ACCES_REFUSE");
      if (!u.googleSub)
        [u] = await this.db
          .update(utilisateurs)
          .set({ googleSub: g.sub })
          .where(eq(utilisateurs.id, u.id))
          .returning();
    }
    if (!u)
      [u] = await this.db
        .insert(utilisateurs)
        .values({ googleSub: g.sub, langue, prenom: g.prenom, nom: g.nom })
        .returning();
    if (u!.statut !== "actif") throw new ErreurApi("ACCES_REFUSE");
    return this.ouvrirSession(u!.id, appareil);
  }

  /** Compte rattaché à cet e-mail vérifié, créé s'il n'existe pas (sans doublon en concurrence). */
  async trouverOuCreerParEmail(
    email: string,
    valeurs: { langue?: Langue; prenom?: string | null; nom?: string | null },
  ) {
    const lire = () =>
      this.db
        .select()
        .from(utilisateurs)
        .where(sql`lower(${utilisateurs.email}) = ${email}`)
        .then((l) => l[0]);
    const existant = await lire();
    if (existant) return existant;
    try {
      const [cree] = await this.db
        .insert(utilisateurs)
        .values({ email, ...valeurs })
        .returning();
      return cree!;
    } catch (e) {
      if (infosErreurPg(e)?.code !== CODES_PG.violationUnicite) throw e;
      const apres = await lire();
      if (!apres) throw e;
      return apres;
    }
  }

  async ouvrirSession(utilisateurId: string, appareil?: string): Promise<ReponseConnexion> {
    const profil = await this.profil(utilisateurId);
    const jetonRafraichissement = randomBytes(48).toString("base64url");
    await this.db.insert(sessions).values({
      utilisateurId,
      jetonHash: sha256(jetonRafraichissement),
      expireLe: new Date(Date.now() + this.config.REFRESH_TTL_JOURS * 86_400_000),
      appareil: appareil ?? null,
    });
    const jetonAcces = await this.jwt.signAsync({ sub: utilisateurId });
    return { jetonAcces, jetonRafraichissement, utilisateur: profil };
  }

  /** Rotation du jeton de rafraîchissement : l'ancien est révoqué. */
  async rafraichir(jeton: string): Promise<ReponseConnexion> {
    const [session] = await this.db
      .update(sessions)
      .set({ revoqueLe: new Date() })
      .where(
        and(
          eq(sessions.jetonHash, sha256(jeton)),
          isNull(sessions.revoqueLe),
          gt(sessions.expireLe, new Date()),
        ),
      )
      .returning();
    if (!session) throw new ErreurApi("JETON_INVALIDE");
    const [u] = await this.db
      .select()
      .from(utilisateurs)
      .where(eq(utilisateurs.id, session.utilisateurId));
    if (!u || u.statut !== "actif") throw new ErreurApi("JETON_INVALIDE");
    return this.ouvrirSession(u.id, session.appareil ?? undefined);
  }

  async deconnecter(jeton: string) {
    await this.db
      .update(sessions)
      .set({ revoqueLe: new Date() })
      .where(eq(sessions.jetonHash, sha256(jeton)));
  }

  /** Vérifie un jeton d'accès et renvoie l'utilisateur actif correspondant. */
  async utilisateurDepuisJeton(jeton: string): Promise<UtilisateurConnecte> {
    let sub: string;
    try {
      ({ sub } = await this.jwt.verifyAsync<{ sub: string }>(jeton));
    } catch {
      throw new ErreurApi("JETON_INVALIDE");
    }
    const [u] = await this.db.select().from(utilisateurs).where(eq(utilisateurs.id, sub));
    if (!u || u.statut !== "actif") throw new ErreurApi("JETON_INVALIDE");
    return {
      id: u.id,
      telephone: u.telephone,
      langue: u.langue === "en" ? "fr" : u.langue,
      admin: u.rolePlateforme === "admin",
    };
  }

  /** Profil et agences dont l'utilisateur est membre. */
  async profil(utilisateurId: string) {
    const [u] = await this.db.select().from(utilisateurs).where(eq(utilisateurs.id, utilisateurId));
    if (!u) throw new ErreurApi("INTROUVABLE");
    const mesAgences = await this.db
      .select({
        id: agences.id,
        raisonSociale: agences.raisonSociale,
        statut: agences.statut,
        role: membresAgence.role,
        permissions: membresAgence.permissions,
      })
      .from(membresAgence)
      .innerJoin(agences, eq(agences.id, membresAgence.agenceId))
      .where(and(eq(membresAgence.utilisateurId, utilisateurId), eq(membresAgence.actif, true)));
    return {
      id: u.id,
      telephone: u.telephone,
      telephoneContact: u.telephoneContact,
      email: u.email,
      google: u.googleSub !== null,
      nom: u.nom,
      prenom: u.prenom,
      dateNaissance: u.dateNaissance,
      langue: u.langue,
      admin: u.rolePlateforme === "admin",
      consentementLe: u.consentementLe,
      agences: mesAgences,
    };
  }
}
