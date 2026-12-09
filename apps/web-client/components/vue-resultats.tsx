"use client";

import { cx } from "@lvb/ui";
import { useTranslations } from "next-intl";
import dynamic from "next/dynamic";
import { useState, type ReactNode } from "react";

export type PointCarte = {
  id: string;
  lat: number | null;
  lon: number | null;
  prix: number;
  libelle: string;
};

// Leaflet n'est chargé que si l'utilisateur ouvre la carte (économie de données en 3G).
const Carte = dynamic(() => import("./carte-leaflet").then((m) => m.CarteLeaflet), { ssr: false });

export function VueResultats({
  points,
  requete,
  children,
}: {
  points: PointCarte[];
  requete: string;
  children: ReactNode;
}) {
  const t = useTranslations();
  const [vue, setVue] = useState<"liste" | "carte">("liste");
  return (
    <div className="flex flex-col gap-3">
      {/* Contrôle segmenté façon iOS. */}
      <div className="inline-flex gap-0.5 self-end rounded-full bg-champ p-1">
        {(["liste", "carte"] as const).map((v) => (
          <button
            key={v}
            type="button"
            aria-pressed={vue === v}
            onClick={() => setVue(v)}
            className={cx(
              "h-8 rounded-full px-4 text-[13px] font-medium transition",
              vue === v
                ? "bg-surface text-encre shadow-[0_1px_3px_rgb(0_0_0/0.12)]"
                : "text-attenue hover:text-encre",
            )}
          >
            {t(`client.recherche.${v}`)}
          </button>
        ))}
      </div>
      {vue === "liste" ? children : <Carte points={points} requete={requete} />}
    </div>
  );
}
