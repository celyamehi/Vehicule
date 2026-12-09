import { type Langue, WILAYA_BEJAIA, nomWilaya } from "@lvb/shared";
import { BadgeCheck, MapPin, ReceiptText, Timer } from "lucide-react";
import { getTranslations, setRequestLocale } from "next-intl/server";
import { FormulaireRecherche } from "@/components/formulaire-recherche";
import { Link } from "@/i18n/navigation";
import { VILLES, datesParDefaut } from "@/lib/recherche";

export const dynamic = "force-dynamic";

const ATOUTS = [
  ["atoutPrix", "atoutPrixTexte", ReceiptText],
  ["atoutAgences", "atoutAgencesTexte", BadgeCheck],
  ["atoutRapide", "atoutRapideTexte", Timer],
] as const;

export default async function Accueil({ params }: { params: Promise<{ locale: string }> }) {
  const { locale } = await params;
  setRequestLocale(locale);
  const t = await getTranslations();
  const dates = datesParDefaut();
  return (
    <div className="flex flex-col gap-16 sm:gap-20">
      <section className="relative -mx-4 overflow-hidden px-4 pb-6 pt-12 sm:mx-0 sm:rounded-[2.5rem] sm:px-10 sm:pb-12 sm:pt-20">
        {/* Fond sobre : un seul halo d'accent, sans image (léger en 3G). */}
        <div className="absolute inset-0 -z-10 bg-gradient-to-b from-surface to-fond" aria-hidden />
        <div
          className="absolute -top-40 start-1/2 -z-10 h-80 w-[36rem] -translate-x-1/2 rounded-full bg-marque-200/45 blur-3xl rtl:translate-x-1/2"
          aria-hidden
        />

        <div className="mx-auto max-w-3xl text-center">
          <span className="mb-5 inline-flex items-center gap-1.5 verre rounded-full px-3 py-1 text-xs font-medium text-marque-700 ring-1 ring-separateur">
            <MapPin className="size-3.5" strokeWidth={2} />
            {nomWilaya(WILAYA_BEJAIA, locale as Langue)}
          </span>
          <h1 className="text-balance text-[36px] font-semibold leading-[1.06] tracking-[-0.03em] sm:text-[60px]">
            {t("client.accueil.titre")}
          </h1>
          <p className="mx-auto mt-5 max-w-xl text-pretty text-[17px] leading-relaxed text-attenue sm:text-[19px]">
            {t("client.accueil.sousTitre")}
          </p>
        </div>
        <div className="mx-auto mt-10 max-w-4xl">
          <FormulaireRecherche debut={dates.debut} fin={dates.fin} />
        </div>
      </section>

      <section className="grid gap-4 sm:grid-cols-3">
        {ATOUTS.map(([titre, texte, Icone]) => (
          <div
            key={titre}
            className="rounded-[var(--radius-carte)] bg-surface p-7 shadow-[var(--shadow-douce)]"
          >
            <span className="mb-5 inline-flex size-12 items-center justify-center rounded-2xl bg-marque-50 text-marque-600">
              <Icone className="size-6" strokeWidth={1.8} />
            </span>
            <h2 className="mb-1.5 text-[17px] font-semibold">{t(`client.accueil.${titre}`)}</h2>
            <p className="text-[15px] leading-relaxed text-attenue">
              {t(`client.accueil.${texte}`)}
            </p>
          </div>
        ))}
      </section>

      <section>
        <h2 className="mb-5 text-[24px] font-semibold tracking-tight">
          {t("client.accueil.villes")}
        </h2>
        <div className="flex flex-wrap gap-2">
          {VILLES.map((v) => (
            <Link
              key={v.slug}
              href={`/location-voiture/${v.slug}`}
              className="inline-flex items-center gap-1.5 rounded-full bg-surface px-4 py-2 text-[15px] font-medium shadow-[var(--shadow-douce)] transition hover:-translate-y-0.5 hover:text-marque-700 active:scale-[0.98]"
            >
              <MapPin className="size-4 text-marque-500" strokeWidth={2} />
              {v.commune}
            </Link>
          ))}
        </div>
      </section>
    </div>
  );
}
