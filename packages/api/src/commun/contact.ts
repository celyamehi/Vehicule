import { utilisateurs } from "@lvb/db";
import { sql } from "drizzle-orm";

/**
 * Numéro à afficher pour joindre un client : le numéro vérifié (connexion SMS ou saisi au
 * comptoir) ou, à défaut, celui qu'il a déclaré dans son profil (compte e-mail / Google, D45).
 */
export const telephoneClient = sql<
  string | null
>`coalesce(${utilisateurs.telephone}, ${utilisateurs.telephoneContact})`;

type Personne = {
  telephone: string | null;
  telephoneContact: string | null;
  email: string | null;
  prenom: string | null;
  nom: string | null;
};

export const telephoneDe = (u: Personne) => u.telephone ?? u.telephoneContact;

/** Nom à afficher : prénom + nom, sinon le téléphone, sinon l'e-mail. */
export const nomDe = (u: Personne) =>
  [u.prenom, u.nom].filter(Boolean).join(" ") || telephoneDe(u) || u.email || "—";
