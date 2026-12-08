import { Inject, Injectable } from "@nestjs/common";
import { createRemoteJWKSet, jwtVerify } from "jose";
import { ErreurApi } from "../commun/erreur-api.js";
import { CONFIG, type Config } from "../config.js";

export type IdentiteGoogle = {
  sub: string;
  email: string | null;
  emailVerifie: boolean;
  prenom: string | null;
  nom: string | null;
};

/** Vérifie le jeton d'identité Google (remplaçable dans les tests). */
export abstract class VerificateurGoogle {
  abstract verifier(credential: string): Promise<IdentiteGoogle>;
}

const CLES_GOOGLE = createRemoteJWKSet(new URL("https://www.googleapis.com/oauth2/v3/certs"));

/** Signature vérifiée avec les clés publiques de Google, émetteur et audience contrôlés. */
@Injectable()
export class VerificateurGoogleJose extends VerificateurGoogle {
  constructor(@Inject(CONFIG) private readonly config: Config) {
    super();
  }

  async verifier(credential: string): Promise<IdentiteGoogle> {
    if (!this.config.GOOGLE_CLIENT_ID) throw new ErreurApi("METHODE_INDISPONIBLE");
    try {
      const { payload } = await jwtVerify(credential, CLES_GOOGLE, {
        issuer: ["https://accounts.google.com", "accounts.google.com"],
        audience: this.config.GOOGLE_CLIENT_ID,
      });
      if (!payload.sub) throw new Error("sub manquant");
      return {
        sub: payload.sub,
        email: typeof payload.email === "string" ? payload.email.toLowerCase() : null,
        emailVerifie: payload.email_verified === true,
        prenom: typeof payload.given_name === "string" ? payload.given_name : null,
        nom: typeof payload.family_name === "string" ? payload.family_name : null,
      };
    } catch {
      throw new ErreurApi("JETON_INVALIDE");
    }
  }
}
