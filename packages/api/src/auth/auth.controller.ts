import { Controller, Get, HttpCode, Post } from "@nestjs/common";
import { ApiTags } from "@nestjs/swagger";
import { type Langue, schemas } from "@lvb/shared";
import type { z } from "zod";
import { LangueRequete } from "../commun/langue.js";
import { Corps, DocCorps } from "../commun/zod.js";
import { AuthService } from "./auth.service.js";
import { AdresseIp, Public } from "./decorateurs.js";

@ApiTags("Auth")
@Controller("auth")
export class AuthController {
  constructor(private readonly auth: AuthService) {}

  /** Moyens de connexion disponibles (e-mail, SMS, Google) pour l'écran de connexion. */
  @Public()
  @Get("methodes")
  methodes() {
    return this.auth.methodes();
  }

  /** Code envoyé par e-mail (moyen de connexion principal, décision D45). */
  @Public()
  @Post("email/envoyer")
  @HttpCode(200)
  @DocCorps(schemas.emailEnvoyer)
  envoyerEmail(
    @Corps(schemas.emailEnvoyer) corps: z.output<typeof schemas.emailEnvoyer>,
    @LangueRequete() langue: Langue,
    @AdresseIp() ip: string | null,
  ) {
    return this.auth.envoyerCode({ email: corps.email }, langue, ip);
  }

  @Public()
  @Post("email/verifier")
  @HttpCode(200)
  @DocCorps(schemas.emailVerifier)
  verifierEmail(
    @Corps(schemas.emailVerifier) corps: z.output<typeof schemas.emailVerifier>,
    @LangueRequete() langue: Langue,
  ) {
    return this.auth.verifierCode({ email: corps.email }, corps.code, langue, corps.appareil);
  }

  /** Connexion Google (si GOOGLE_CLIENT_ID est configuré). */
  @Public()
  @Post("google")
  @HttpCode(200)
  @DocCorps(schemas.connexionGoogle)
  google(
    @Corps(schemas.connexionGoogle) corps: z.output<typeof schemas.connexionGoogle>,
    @LangueRequete() langue: Langue,
  ) {
    return this.auth.connexionGoogle(corps.credential, langue, corps.appareil);
  }

  /** Code par SMS : seulement si CONNEXION_SMS est actif (pas de fournisseur SMS en production). */
  @Public()
  @Post("otp/envoyer")
  @HttpCode(200)
  @DocCorps(schemas.otpEnvoyer)
  envoyer(
    @Corps(schemas.otpEnvoyer) corps: z.output<typeof schemas.otpEnvoyer>,
    @LangueRequete() langue: Langue,
    @AdresseIp() ip: string | null,
  ) {
    return this.auth.envoyerCode({ telephone: corps.telephone }, langue, ip);
  }

  @Public()
  @Post("otp/verifier")
  @HttpCode(200)
  @DocCorps(schemas.otpVerifier)
  verifier(
    @Corps(schemas.otpVerifier) corps: z.output<typeof schemas.otpVerifier>,
    @LangueRequete() langue: Langue,
  ) {
    return this.auth.verifierCode(
      { telephone: corps.telephone },
      corps.code,
      langue,
      corps.appareil,
    );
  }

  @Public()
  @Post("rafraichir")
  @HttpCode(200)
  @DocCorps(schemas.rafraichir)
  rafraichir(@Corps(schemas.rafraichir) corps: z.output<typeof schemas.rafraichir>) {
    return this.auth.rafraichir(corps.jetonRafraichissement);
  }

  @Public()
  @Post("deconnexion")
  @HttpCode(204)
  @DocCorps(schemas.rafraichir)
  async deconnexion(@Corps(schemas.rafraichir) corps: z.output<typeof schemas.rafraichir>) {
    await this.auth.deconnecter(corps.jetonRafraichissement);
  }
}
