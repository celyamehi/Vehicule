import { Injectable, Logger } from "@nestjs/common";
import { agences, membresAgence, notifications, utilisateurs } from "@lvb/db";
import { type Langue, traduire } from "@lvb/shared";
import { and, eq } from "drizzle-orm";
import { FournisseurEmail } from "../auth/email.js";
import { FournisseurSms } from "../auth/sms.js";
import { type Base, InjectBase } from "../base.js";

type CleSms =
  "reservationRecue" | "reservationConfirmee" | "reservationRefusee" | "reservationExpiree";

/** Notifications dans l'application + e-mail ou SMS (section 3.4, D45). Les échecs d'envoi ne bloquent jamais l'action. */
@Injectable()
export class NotificationsService {
  private readonly log = new Logger("Notifications");

  constructor(
    @InjectBase() private readonly db: Base,
    private readonly sms: FournisseurSms,
    private readonly email: FournisseurEmail,
  ) {}

  async notifier(
    utilisateurId: string,
    type: string,
    donnees: Record<string, string | number>,
    sms?: { cle: CleSms; valeurs: Record<string, string | number> },
  ) {
    try {
      await this.db
        .insert(notifications)
        .values({ utilisateurId, type, donnees, canal: sms ? "sms" : "app" });
      if (sms) {
        const [u] = await this.db
          .select({
            telephone: utilisateurs.telephone,
            email: utilisateurs.email,
            langue: utilisateurs.langue,
          })
          .from(utilisateurs)
          .where(eq(utilisateurs.id, utilisateurId));
        if (u) {
          const langue: Langue = u.langue === "en" ? "fr" : u.langue;
          const texte = traduire(langue, `sms.${sms.cle}`, sms.valeurs);
          // E-mail en priorité (gratuit, D45) ; SMS si le compte n'a qu'un numéro vérifié.
          if (u.email)
            await this.email.envoyer(u.email, traduire(langue, "email.sujetNotification"), texte);
          else if (u.telephone) await this.sms.envoyer(u.telephone, texte);
        }
      }
    } catch (e) {
      this.log.warn(`Notification non envoyée : ${(e as Error).message}`);
    }
  }

  /**
   * Prévient l'agence d'une nouvelle demande en ligne (décision D35) : notification pour les
   * membres qui peuvent l'accepter, et SMS au numéro de l'agence pour ne rien manquer quand le
   * logiciel est fermé. La langue du SMS est celle du gérant.
   */
  async notifierAgence(
    agenceId: string,
    donnees: { code: string; vehicule: string; date: string },
  ) {
    try {
      const membres = await this.db
        .select({
          utilisateurId: membresAgence.utilisateurId,
          role: membresAgence.role,
          permissions: membresAgence.permissions,
          langue: utilisateurs.langue,
          email: utilisateurs.email,
        })
        .from(membresAgence)
        .innerJoin(utilisateurs, eq(utilisateurs.id, membresAgence.utilisateurId))
        .where(and(eq(membresAgence.agenceId, agenceId), eq(membresAgence.actif, true)));
      const destinataires = membres.filter(
        (m) => m.role === "gerant" || m.permissions.includes("reservations.accepter"),
      );
      if (destinataires.length)
        await this.db.insert(notifications).values(
          destinataires.map((m) => ({
            utilisateurId: m.utilisateurId,
            type: "reservation_creee",
            donnees,
            canal: "app",
          })),
        );
      const [agence] = await this.db
        .select({ telephone: agences.telephone })
        .from(agences)
        .where(eq(agences.id, agenceId));
      const gerant = membres.find((m) => m.role === "gerant");
      const langue: Langue = !gerant || gerant.langue === "en" ? "fr" : gerant.langue;
      if (agence)
        await this.sms.envoyer(
          agence.telephone,
          traduire(langue, "sms.nouvelleDemandeAgence", donnees),
        );
      // E-mail à chaque destinataire, dans sa langue (gratuit, ne dépend pas d'un fournisseur SMS).
      for (const m of destinataires)
        if (m.email) {
          const l: Langue = m.langue === "en" ? "fr" : m.langue;
          await this.email.envoyer(
            m.email,
            traduire(l, "email.sujetNotification"),
            traduire(l, "sms.nouvelleDemandeAgence", donnees),
          );
        }
    } catch (e) {
      this.log.warn(`Notification agence non envoyée : ${(e as Error).message}`);
    }
  }
}
