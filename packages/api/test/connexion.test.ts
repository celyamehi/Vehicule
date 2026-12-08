/**
 * Connexion par e-mail et par Google, limite d'envoi des codes par adresse IP (décision D45).
 */
import { randomUUID } from "node:crypto";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { VerificateurGoogle } from "../src/auth/google.js";
import {
  type Contexte,
  api,
  connecter,
  creerAgenceValidee,
  demarrer,
  nouveauTelephone,
  periode,
} from "./outils.js";

const nouvelEmail = () => `test-${randomUUID().slice(0, 8)}@exemple.dz`;

/** Démarre une API avec des variables d'environnement propres à un test, puis les remet. */
async function demarrerAvec(env: Record<string, string>) {
  const avant = Object.fromEntries(Object.keys(env).map((k) => [k, process.env[k]]));
  Object.assign(process.env, env);
  try {
    return await demarrer();
  } finally {
    for (const [k, v] of Object.entries(avant))
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
  }
}

let ctx: Contexte;
let admin: Awaited<ReturnType<typeof connecter>>;

beforeAll(async () => {
  ctx = await demarrerAvec({ GOOGLE_CLIENT_ID: "client-test.apps.googleusercontent.com" });
  admin = await connecter(ctx, nouveauTelephone(), { admin: true });
});
afterAll(async () => {
  await ctx?.app.close();
});

/** Connexion complète par e-mail (le code est lu dans la boîte de test). */
async function connecterParEmail(email: string) {
  await api(ctx).post("/auth/email/envoyer", { email }).expect(200);
  const code = /(\d{6})/.exec(ctx.email.dernierPour(email)!.texte)![1];
  const r = await api(ctx).post("/auth/email/verifier", { email, code }).expect(200);
  return { jeton: r.body.jetonAcces as string, utilisateur: r.body.utilisateur };
}

describe("connexion par e-mail", () => {
  it("annonce les moyens de connexion disponibles", async () => {
    const r = await api(ctx).get("/auth/methodes").expect(200);
    expect(r.body).toEqual({
      email: true,
      sms: true, // hors production
      googleClientId: "client-test.apps.googleusercontent.com",
    });
  });

  it("crée le compte au premier code, retrouve le même ensuite (casse ignorée)", async () => {
    const email = nouvelEmail();
    const premier = await connecterParEmail(email);
    expect(premier.utilisateur.email).toBe(email);
    expect(premier.utilisateur.telephone).toBeNull();
    const envoye = ctx.email.dernierPour(email)!;
    expect(envoye.sujet).toMatch(/\d{6}/);

    const second = await connecterParEmail(email.toUpperCase());
    expect(second.utilisateur.id).toBe(premier.utilisateur.id);
    await api(ctx, second.jeton).get("/moi").expect(200);
  });

  it("refuse un mauvais code, puis bloque après 5 essais ; un code ne sert qu'une fois", async () => {
    const email = nouvelEmail();
    await api(ctx).post("/auth/email/envoyer", { email }).expect(200);
    const bon = /(\d{6})/.exec(ctx.email.dernierPour(email)!.texte)![1]!;
    const faux = bon === "000000" ? "111111" : "000000";
    for (let i = 0; i < 5; i++)
      await api(ctx).post("/auth/email/verifier", { email, code: faux }).expect(401);
    const bloque = await api(ctx).post("/auth/email/verifier", { email, code: bon }).expect(429);
    expect(bloque.body.code).toBe("TROP_DE_TENTATIVES");

    const autre = nouvelEmail();
    await api(ctx).post("/auth/email/envoyer", { email: autre }).expect(200);
    const code = /(\d{6})/.exec(ctx.email.dernierPour(autre)!.texte)![1];
    await api(ctx).post("/auth/email/verifier", { email: autre, code }).expect(200);
    await api(ctx).post("/auth/email/verifier", { email: autre, code }).expect(401);
  });

  it("l'e-mail ne se modifie pas par le profil ; le téléphone de contact, si", async () => {
    const { jeton, utilisateur } = await connecterParEmail(nouvelEmail());
    const victime = nouvelEmail();
    const r = await api(ctx, jeton)
      .patch("/moi", { email: victime, telephoneContact: "0550 11 22 33" })
      .expect(200);
    expect(r.body.email).toBe(utilisateur.email);
    expect(r.body.telephoneContact).toBe("+213550112233");
    // La vraie propriétaire de l'adresse arrive dans son propre compte, pas dans celui-ci.
    const sienne = await connecterParEmail(victime);
    expect(sienne.utilisateur.id).not.toBe(utilisateur.id);
  });

  it("réserver en ligne exige un numéro pour que l'agence puisse joindre le client", async () => {
    const a = await creerAgenceValidee(ctx, admin);
    const { jeton } = await connecterParEmail(nouvelEmail());
    const refus = await api(ctx, jeton)
      .post("/reservations", { vehiculeId: a.vehicule.id, ...periode(40) })
      .expect(422);
    expect(refus.body.code).toBe("TELEPHONE_REQUIS");
  });

  it("le gérant invite un employé par e-mail ; l'employé se connecte avec cet e-mail", async () => {
    const a = await creerAgenceValidee(ctx, admin);
    const email = nouvelEmail();
    await a.g
      .post("/agence/membres", {
        email,
        nom: "Mansouri",
        prenom: "Lynda",
        permissions: ["etats_des_lieux"],
      })
      .expect(201);
    const membres = await a.g.get("/agence/membres").expect(200);
    expect(membres.body.map((m: { email: string | null }) => m.email)).toContain(email);

    const employe = await connecterParEmail(email);
    expect(employe.utilisateur.agences.map((x: { id: string }) => x.id)).toContain(a.agenceId);
    await api(ctx, employe.jeton, a.agenceId).get("/agence/vehicules").expect(200);
    // Ni e-mail ni téléphone : refusé.
    await a.g.post("/agence/membres", { nom: "X", prenom: "Y" }).expect(400);
  });
});

describe("connexion Google", () => {
  const google = () => ctx.app.get(VerificateurGoogle);

  it("crée le compte, puis le retrouve par l'identifiant Google", async () => {
    const sub = randomUUID();
    const email = nouvelEmail();
    vi.spyOn(google(), "verifier").mockResolvedValue({
      sub,
      email,
      emailVerifie: true,
      prenom: "Amel",
      nom: "Haddad",
    });
    const r1 = await api(ctx)
      .post("/auth/google", { credential: "x".repeat(40) })
      .expect(200);
    expect(r1.body.utilisateur).toMatchObject({ email, prenom: "Amel", google: true });
    const r2 = await api(ctx)
      .post("/auth/google", { credential: "x".repeat(40) })
      .expect(200);
    expect(r2.body.utilisateur.id).toBe(r1.body.utilisateur.id);
  });

  it("relie Google au compte déjà ouvert avec le même e-mail vérifié", async () => {
    const email = nouvelEmail();
    const parEmail = await connecterParEmail(email);
    vi.spyOn(google(), "verifier").mockResolvedValue({
      sub: randomUUID(),
      email,
      emailVerifie: true,
      prenom: null,
      nom: null,
    });
    const r = await api(ctx)
      .post("/auth/google", { credential: "x".repeat(40) })
      .expect(200);
    expect(r.body.utilisateur.id).toBe(parEmail.utilisateur.id);
  });

  it("ne relie pas un e-mail non vérifié par Google à un compte existant", async () => {
    const email = nouvelEmail();
    const parEmail = await connecterParEmail(email);
    vi.spyOn(google(), "verifier").mockResolvedValue({
      sub: randomUUID(),
      email,
      emailVerifie: false,
      prenom: null,
      nom: null,
    });
    const r = await api(ctx)
      .post("/auth/google", { credential: "x".repeat(40) })
      .expect(200);
    expect(r.body.utilisateur.id).not.toBe(parEmail.utilisateur.id);
    expect(r.body.utilisateur.email).toBeNull();
  });

  it("refuse un jeton que Google ne reconnaît pas", async () => {
    vi.restoreAllMocks();
    const r = await api(ctx)
      .post("/auth/google", { credential: "x".repeat(40) })
      .expect(401);
    expect(r.body.code).toBe("JETON_INVALIDE");
  });
});

describe("configuration", () => {
  it("sans GOOGLE_CLIENT_ID ni SMS, seule la connexion par e-mail est proposée", async () => {
    const c = await demarrerAvec({ CONNEXION_SMS: "false" });
    try {
      const r = await api(c).get("/auth/methodes").expect(200);
      expect(r.body).toEqual({ email: true, sms: false, googleClientId: null });
      const sms = await api(c)
        .post("/auth/otp/envoyer", { telephone: nouveauTelephone() })
        .expect(404);
      expect(sms.body.code).toBe("METHODE_INDISPONIBLE");
      await api(c)
        .post("/auth/google", { credential: "x".repeat(40) })
        .expect(404);
    } finally {
      await c.app.close();
    }
  });

  it("limite les codes demandés depuis une même adresse IP (derrière un proxy)", async () => {
    const c = await demarrerAvec({ TRUST_PROXY: "1", OTP_MAX_ENVOIS_PAR_IP_HEURE: "3" });
    try {
      const ip = `203.0.113.${Math.floor(Math.random() * 250) + 1}`;
      const envoyer = (corps: object, depuis = ip) =>
        api(c).post("/auth/email/envoyer", corps).set("X-Forwarded-For", depuis);
      // Chaque demande vise une adresse différente : seule la limite par IP peut bloquer.
      for (let i = 0; i < 3; i++) await envoyer({ email: nouvelEmail() }).expect(200);
      const bloque = await envoyer({ email: nouvelEmail() }).expect(429);
      expect(bloque.body.code).toBe("TROP_DE_TENTATIVES");
      await api(c)
        .post("/auth/otp/envoyer", { telephone: nouveauTelephone() })
        .set("X-Forwarded-For", ip)
        .expect(429);
      // Une autre adresse IP n'est pas concernée.
      await envoyer({ email: nouvelEmail() }, "198.51.100.7").expect(200);
    } finally {
      await c.app.close();
    }
  });
});
