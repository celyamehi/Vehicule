import type { Langue, PermissionEmploye, RoleMembre } from "@lvb/shared";
import type { Request } from "express";

export type UtilisateurConnecte = {
  id: string;
  /** Absent pour un compte ouvert par e-mail ou Google. */
  telephone: string | null;
  langue: Langue;
  admin: boolean;
};

export type ContexteAgence = {
  agenceId: string;
  role: RoleMembre;
  permissions: PermissionEmploye[];
  statutAgence: "en_attente" | "validee" | "suspendue";
};

export type RequeteAuth = Request & {
  utilisateur?: UtilisateurConnecte;
  agence?: ContexteAgence;
};
