import { Inject, Injectable, Logger } from "@nestjs/common";
import { createTransport, type Transporter } from "nodemailer";
import { CONFIG, type Config } from "../config.js";

/**
 * Fournisseur d'envoi d'e-mails (décision D45) : interface remplaçable, comme pour les SMS.
 * En production : n'importe quel serveur SMTP (offres gratuites de Brevo, Gmail…).
 */
export abstract class FournisseurEmail {
  abstract envoyer(destinataire: string, sujet: string, texte: string): Promise<void>;
}

/** Développement et tests : l'e-mail est écrit dans les logs et gardé en mémoire. */
@Injectable()
export class EmailConsole extends FournisseurEmail {
  private readonly log = new Logger("Email");
  readonly envoyes: { destinataire: string; sujet: string; texte: string }[] = [];

  async envoyer(destinataire: string, sujet: string, texte: string) {
    this.envoyes.push({ destinataire, sujet, texte });
    if (this.envoyes.length > 200) this.envoyes.shift();
    this.log.log(`→ ${destinataire} : ${sujet}`);
  }

  dernierPour(destinataire: string) {
    return [...this.envoyes].reverse().find((e) => e.destinataire === destinataire.toLowerCase());
  }
}

/** Envoi réel par SMTP (adresse du serveur dans SMTP_URL, expéditeur dans EMAIL_EXPEDITEUR). */
@Injectable()
export class EmailSmtp extends FournisseurEmail {
  private readonly transport: Transporter;

  constructor(@Inject(CONFIG) private readonly config: Config) {
    super();
    this.transport = createTransport(config.SMTP_URL!);
  }

  async envoyer(destinataire: string, sujet: string, texte: string) {
    await this.transport.sendMail({
      from: this.config.EMAIL_EXPEDITEUR,
      to: destinataire,
      subject: sujet,
      text: texte,
    });
  }
}
