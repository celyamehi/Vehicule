"use client";

import { useLocale, useTranslations } from "next-intl";
import { useEffect, useRef, useState, type FormEvent } from "react";
import type { Jetons } from "./client-api.js";
import { Bouton, Case, Champ, Message, Saisie } from "./composants.js";
import { useMessageErreur } from "./erreurs.js";
import { type Profil, useSession } from "./session.js";

type Methodes = { email: boolean; sms: boolean; googleClientId: string | null };
type ReponseConnexion = Jetons & { utilisateur: Profil };

type Google = {
  accounts: {
    id: {
      initialize: (o: { client_id: string; callback: (r: { credential: string }) => void }) => void;
      renderButton: (el: HTMLElement, o: Record<string, string | number>) => void;
    };
  };
};

/** Charge une seule fois le script Google Identity Services. */
let scriptGoogle: Promise<Google> | null = null;
function chargerGoogle(): Promise<Google> {
  scriptGoogle ??= new Promise((ok, ko) => {
    const s = document.createElement("script");
    s.src = "https://accounts.google.com/gsi/client";
    s.async = true;
    s.onload = () => ok((window as unknown as { google: Google }).google);
    s.onerror = () => {
      scriptGoogle = null;
      ko(new Error("google"));
    };
    document.head.appendChild(s);
  });
  return scriptGoogle;
}

/** Bouton « Continuer avec Google » (affiché seulement si l'API a un identifiant Google). */
function BoutonGoogle({
  clientId,
  onCredential,
}: {
  clientId: string;
  onCredential: (credential: string) => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const locale = useLocale();
  const rappel = useRef(onCredential);
  rappel.current = onCredential;

  useEffect(() => {
    let actif = true;
    chargerGoogle()
      .then((google) => {
        if (!actif || !ref.current) return;
        google.accounts.id.initialize({
          client_id: clientId,
          callback: (r) => rappel.current(r.credential),
        });
        google.accounts.id.renderButton(ref.current, {
          theme: "outline",
          size: "large",
          shape: "pill",
          text: "continue_with",
          width: 300,
          locale: locale === "kab" ? "fr" : locale,
        });
      })
      .catch(() => undefined);
    return () => {
      actif = false;
    };
  }, [clientId, locale]);

  return <div ref={ref} className="flex min-h-11 justify-center" />;
}

/**
 * Connexion (section 3.1, décision D45) : code envoyé par e-mail, compte Google, et code par SMS
 * seulement si le serveur l'autorise (pas de fournisseur SMS en production pour l'instant).
 */
export function ConnexionOtp({
  avecConsentement = false,
  onConnecte,
}: {
  avecConsentement?: boolean;
  onConnecte?: () => void;
}) {
  const t = useTranslations();
  const { api, connecte } = useSession();
  const messageErreur = useMessageErreur();
  const [methodes, setMethodes] = useState<Methodes>({
    email: true,
    sms: false,
    googleClientId: null,
  });
  const [mode, setMode] = useState<"email" | "telephone">("email");
  const [etape, setEtape] = useState<"saisie" | "code">("saisie");
  const [identifiant, setIdentifiant] = useState("");
  const [code, setCode] = useState("");
  const [consentement, setConsentement] = useState(!avecConsentement);
  const [erreur, setErreur] = useState<string | null>(null);
  const [chargement, setChargement] = useState(false);

  useEffect(() => {
    api
      .get<Methodes>("/auth/methodes")
      .then(setMethodes)
      .catch(() => undefined);
  }, [api]);

  const chemin = mode === "email" ? "/auth/email" : "/auth/otp";
  const corps = (extra: object = {}) =>
    mode === "email" ? { email: identifiant, ...extra } : { telephone: identifiant, ...extra };

  const terminer = async (r: ReponseConnexion) => {
    connecte(r);
    if (avecConsentement && !r.utilisateur.consentementLe)
      await api.patch("/moi", { consentement: true });
    onConnecte?.();
  };

  const executer = async (action: () => Promise<void>) => {
    setErreur(null);
    setChargement(true);
    try {
      await action();
    } catch (err) {
      setErreur(messageErreur(err));
    } finally {
      setChargement(false);
    }
  };

  const envoyer = (e?: FormEvent) => {
    e?.preventDefault();
    return executer(async () => {
      await api.post(`${chemin}/envoyer`, corps());
      setCode("");
      setEtape("code");
    });
  };

  const verifier = (e: FormEvent) => {
    e.preventDefault();
    return executer(async () => {
      await terminer(await api.post<ReponseConnexion>(`${chemin}/verifier`, corps({ code })));
    });
  };

  const google = (credential: string) =>
    executer(async () => {
      await terminer(await api.post<ReponseConnexion>("/auth/google", { credential }));
    });

  const changerMode = (m: "email" | "telephone") => {
    setMode(m);
    setIdentifiant("");
    setEtape("saisie");
    setErreur(null);
  };

  const parEmail = mode === "email";
  const valide = parEmail ? /^\S+@\S+\.\S+$/.test(identifiant.trim()) : identifiant.length >= 9;

  return (
    <div className="flex flex-col gap-4">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">{t("ui.connexionTitre")}</h1>
        <p className="text-sm text-attenue">{t("ui.connexionSousTitre")}</p>
      </div>
      {erreur && <Message ton="erreur">{erreur}</Message>}
      {etape === "saisie" ? (
        <>
          <form onSubmit={envoyer} className="flex flex-col gap-4">
            <Champ
              libelle={t(parEmail ? "commun.email" : "commun.telephone")}
              aide={t(parEmail ? "ui.emailAide" : "ui.telephoneAide")}
            >
              <Saisie
                type={parEmail ? "email" : "tel"}
                inputMode={parEmail ? "email" : "tel"}
                autoComplete={parEmail ? "email" : "tel"}
                dir="ltr"
                required
                value={identifiant}
                onChange={(e) => setIdentifiant(e.target.value)}
              />
            </Champ>
            {avecConsentement && (
              <Case
                libelle={t("ui.consentement")}
                checked={consentement}
                onChange={(e) => setConsentement(e.target.checked)}
              />
            )}
            <Bouton type="submit" chargement={chargement} disabled={!consentement || !valide}>
              {t("ui.envoyerCode")}
            </Bouton>
          </form>
          {methodes.googleClientId && consentement && (
            <>
              <div className="flex items-center gap-3 text-sm text-attenue">
                <span className="h-px flex-1 bg-current opacity-20" />
                {t("ui.ou")}
                <span className="h-px flex-1 bg-current opacity-20" />
              </div>
              <BoutonGoogle clientId={methodes.googleClientId} onCredential={google} />
            </>
          )}
          {methodes.sms && (
            <button
              type="button"
              className="text-sm font-medium text-marque-700 hover:underline"
              onClick={() => changerMode(parEmail ? "telephone" : "email")}
            >
              {t(parEmail ? "ui.parTelephone" : "ui.parEmail")}
            </button>
          )}
        </>
      ) : (
        <form onSubmit={verifier} className="flex flex-col gap-4">
          <p className="text-sm">
            {parEmail
              ? t("ui.codeEnvoyeEmail", { email: identifiant.trim() })
              : t("ui.codeEnvoye", { telephone: identifiant })}
          </p>
          <Champ libelle={t(parEmail ? "ui.codeEmail" : "ui.code")}>
            <Saisie
              inputMode="numeric"
              autoComplete="one-time-code"
              pattern="\d{6}"
              maxLength={6}
              dir="ltr"
              required
              autoFocus
              className="text-center text-2xl tracking-[0.5em]"
              value={code}
              onChange={(e) => setCode(e.target.value.replace(/\D/g, ""))}
            />
          </Champ>
          <Bouton type="submit" chargement={chargement} disabled={code.length !== 6}>
            {t("ui.verifier")}
          </Bouton>
          <div className="flex justify-between text-sm">
            <button
              type="button"
              className="font-medium text-marque-700 hover:underline"
              onClick={() => setEtape("saisie")}
            >
              {t(parEmail ? "ui.changerEmail" : "ui.changerNumero")}
            </button>
            <button
              type="button"
              className="font-medium text-marque-700 hover:underline"
              onClick={() => void envoyer()}
            >
              {t("ui.renvoyer")}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
