import { type Langue, nomWilaya } from "@lvb/shared";
import type { Metadata } from "next";
import { getTranslations, setRequestLocale } from "next-intl/server";
import { notFound } from "next/navigation";
import { AvisAgence, EtoilesServeur } from "@/components/avis-agence";
import { BlocReservation } from "@/components/bloc-reservation";
import { Link } from "@/i18n/navigation";
import { CarFront, ChevronRight } from "lucide-react";
import { datesParDefaut } from "@/lib/recherche";
import { apiServeur } from "@/lib/serveur";
import type { FicheVehicule } from "@/lib/types";

type Props = {
  params: Promise<{ locale: string; id: string }>;
  searchParams: Promise<Record<string, string | undefined>>;
};

export async function generateMetadata({ params }: Props): Promise<Metadata> {
  const { locale, id } = await params;
  const v = await apiServeur<FicheVehicule>(`/vehicules/${id}`, locale, 300);
  if (!v) return {};
  const t = await getTranslations({ locale });
  return {
    title: `${v.marque} ${v.modele} — ${t("client.seo.titreVille", { ville: v.pointRetrait.commune || "Béjaïa" })}`,
    description: `${v.agence.raisonSociale} · ${t(`categories.${v.categorie}`)} · ${t(`boites.${v.boite}`)}`,
    openGraph: v.photos[0] ? { images: [v.photos[0]] } : undefined,
  };
}

/** Fiche véhicule (3.3), rendue côté serveur. */
export default async function Fiche({ params, searchParams }: Props) {
  const { locale, id } = await params;
  setRequestLocale(locale);
  const sp = await searchParams;
  const v = await apiServeur<FicheVehicule>(`/vehicules/${id}`, locale, 300);
  if (!v) notFound();
  const t = await getTranslations();
  const langue = locale as Langue;
  const defaut = datesParDefaut();
  const equipements = Object.entries(v.options)
    .filter(([, actif]) => actif)
    .map(([o]) => o);

  return (
    <div className="grid gap-8 lg:grid-cols-[1fr_380px] lg:gap-10">
      <div className="flex min-w-0 flex-col gap-7">
        <div className="flex snap-x snap-mandatory gap-3 overflow-x-auto rounded-[1.75rem]">
          {v.photos.length === 0 && (
            <div className="flex aspect-[16/10] w-full items-center justify-center rounded-[1.75rem] bg-gradient-to-br from-champ to-fond text-attenue/40">
              <CarFront className="size-24" strokeWidth={1.1} aria-hidden />
            </div>
          )}
          {v.photos.map((p, i) => (
            <img
              key={p}
              src={p}
              alt={`${v.marque} ${v.modele} ${i + 1}`}
              className="aspect-[16/10] w-full shrink-0 snap-center rounded-[1.75rem] object-cover sm:w-[85%]"
              loading={i === 0 ? "eager" : "lazy"}
            />
          ))}
        </div>
        <div>
          <h1 className="text-[28px] font-semibold leading-tight tracking-tight sm:text-[34px]">
            {v.marque} {v.modele}{" "}
            <span className="text-xl font-normal text-attenue">{v.annee}</span>
          </h1>
          <p className="mt-1 text-[17px] text-attenue">{t(`categories.${v.categorie}`)}</p>
        </div>
        <section>
          <h2 className="mb-3 text-[17px] font-semibold tracking-tight">
            {t("client.fiche.caracteristiques")}
          </h2>
          <ul className="flex flex-wrap gap-2 text-sm">
            {[
              t(`boites.${v.boite}`),
              t(`carburants.${v.carburant}`),
              t("client.fiche.places", { n: v.places }),
              ...equipements.map((o) => t(`options.${o}`)),
            ].map((x) => (
              <li
                key={x}
                className="rounded-full bg-surface px-3.5 py-1.5 font-medium shadow-[var(--shadow-douce)]"
              >
                {x}
              </li>
            ))}
          </ul>
        </section>
        <section>
          <h2 className="mb-3 text-[17px] font-semibold tracking-tight">
            {t("client.fiche.conditions")}
          </h2>
          <ul className="flex flex-col divide-y divide-trait rounded-[var(--radius-carte)] bg-surface px-5 text-sm shadow-[var(--shadow-douce)] [&>li]:py-3">
            <li>{t("client.fiche.ageMinimum", { age: v.conditions.ageMinimum })}</li>
            <li>
              {t("client.fiche.permisMinimum", { annees: v.conditions.ancienneteMinPermisAnnees })}
            </li>
            <li>
              {v.kmInclusParJour === null
                ? t("client.fiche.kmIllimite")
                : t("client.fiche.kmInclus", { km: v.kmInclusParJour })}
            </li>
            <li>
              {t("politiques." + v.conditions.politiqueAnnulation)} —{" "}
              {t(`politiques.${v.conditions.politiqueAnnulation}_detail`)}
            </li>
            <li>{t("client.fiche.paiementSurPlace")}</li>
          </ul>
        </section>
        <section className="rounded-[var(--radius-carte)] bg-surface p-5 text-sm shadow-[var(--shadow-douce)] sm:p-6">
          <h2 className="mb-3 text-[17px] font-semibold tracking-tight">
            {t("client.fiche.agence")}
          </h2>
          <div className="flex flex-wrap items-center gap-2">
            <p className="font-medium">{v.agence.raisonSociale}</p>
            {v.agence.noteMoyenne !== null && (
              <span className="inline-flex items-center gap-1.5 text-xs text-attenue">
                <EtoilesServeur
                  note={v.agence.noteMoyenne}
                  label={t("avis.etoiles", { n: v.agence.noteMoyenne })}
                />
                {t("avis.nombre", { n: v.agence.nombreAvis })}
              </span>
            )}
          </div>
          <p className="text-attenue">
            {v.agence.adresse}, {nomWilaya(v.agence.wilaya, langue)}
          </p>
          <h3 className="mt-3 font-medium">{t("client.fiche.lieuRetrait")}</h3>
          <p>
            {v.pointRetrait.nom} — {v.pointRetrait.adresse}
          </p>
          {v.pointRetrait.lat !== null && (
            <a
              className="font-medium text-marque-700 hover:underline"
              target="_blank"
              rel="noreferrer"
              href={`https://www.openstreetmap.org/?mlat=${v.pointRetrait.lat}&mlon=${v.pointRetrait.lon}#map=16/${v.pointRetrait.lat}/${v.pointRetrait.lon}`}
            >
              OpenStreetMap
            </a>
          )}
          <ul className="mt-2 text-xs text-attenue">
            {Object.entries(v.pointRetrait.horaires).map(([j, plages]) => (
              <li key={j}>
                {t(`jours.${j}`)} :{" "}
                <span className="ltr">{plages.map((p) => p.join("–")).join(", ")}</span>
              </li>
            ))}
          </ul>
          {v.agence.slug && (
            <Link
              href={`/agences/${v.agence.slug}`}
              className="mt-3 inline-flex items-center gap-1 font-medium text-marque-700"
            >
              {t("pageAgence.vehicules")} <ChevronRight className="size-4 rtl:rotate-180" />
            </Link>
          )}
        </section>
        <AvisAgence agenceId={v.agence.id} langue={langue} />
      </div>
      <aside className="lg:sticky lg:top-20 lg:self-start">
        <BlocReservation
          vehicule={v}
          debutInitial={sp.debut ?? defaut.debut}
          finInitiale={sp.fin ?? defaut.fin}
        />
      </aside>
    </div>
  );
}
