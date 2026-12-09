//! Génération des PDF (contrat bilingue français / arabe, facture, état des lieux), comme
//! `documents/pdf.ts`. La mise en page est écrite en Typst et compilée en mémoire : Typst
//! met en forme l'arabe (ligatures, sens de lecture) avec la police Noto Naskh Arabic.
//! Les libellés arabes sont seuls sur leur ligne, alignés à droite ; les valeurs (dates,
//! montants, immatriculations) restent en chiffres latins.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use std::sync::LazyLock;
use typst::diag::{FileError, FileResult};
use typst::foundations::{Bytes, Datetime};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_layout::PagedDocument;

use crate::i18n::{Langue, traduire};
use crate::regles::fuseau_alger;

// ---- Monde Typst en mémoire -------------------------------------------------------------------

static POLICES: LazyLock<Vec<Font>> = LazyLock::new(|| {
    [
        &include_bytes!("../polices/noto-sans-latin-400-normal.ttf")[..],
        &include_bytes!("../polices/noto-sans-latin-700-normal.ttf")[..],
        &include_bytes!("../polices/noto-naskh-arabic-arabic-400-normal.ttf")[..],
        &include_bytes!("../polices/noto-naskh-arabic-arabic-700-normal.ttf")[..],
    ]
    .into_iter()
    .flat_map(|o| Font::iter(Bytes::new(o)))
    .collect()
});
static LIVRE: LazyLock<LazyHash<FontBook>> =
    LazyLock::new(|| LazyHash::new(FontBook::from_fonts(POLICES.iter())));
static BIBLIOTHEQUE: LazyLock<LazyHash<Library>> =
    LazyLock::new(|| LazyHash::new(Library::default()));

fn fichier(chemin: &str) -> FileId {
    RootedPath::new(VirtualRoot::Project, VirtualPath::new(chemin).expect("chemin virtuel"))
        .intern()
}

struct Monde {
    principal: Source,
    images: Vec<(FileId, Bytes)>,
}

impl World for Monde {
    fn library(&self) -> &LazyHash<Library> {
        &BIBLIOTHEQUE
    }
    fn book(&self) -> &LazyHash<FontBook> {
        &LIVRE
    }
    fn main(&self) -> FileId {
        self.principal.id()
    }
    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.principal.id() {
            Ok(self.principal.clone())
        } else {
            Err(FileError::NotSource)
        }
    }
    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.images
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, b)| b.clone())
            .ok_or(FileError::AccessDenied)
    }
    fn font(&self, index: usize) -> Option<Font> {
        POLICES.get(index).cloned()
    }
    fn today(&self, _offset: Option<typst::foundations::Duration>) -> Option<Datetime> {
        None
    }
}

/// Document en cours d'écriture : code Typst et images jointes.
pub struct Doc {
    code: String,
    images: Vec<Vec<u8>>,
}

/// Vrai pour une image PNG ou JPEG (seuls formats repris dans les PDF, comme pdfkit).
fn image_lisible(o: &[u8]) -> bool {
    o.starts_with(b"\x89PNG\r\n\x1a\n") || o.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// Chaîne Typst entre guillemets.
fn s(t: &str) -> String {
    let mut r = String::with_capacity(t.len() + 2);
    r.push('"');
    for c in t.chars() {
        match c {
            '\\' => r.push_str("\\\\"),
            '"' => r.push_str("\\\""),
            '\n' => r.push_str("\\n"),
            '\r' => {}
            c => r.push(c),
        }
    }
    r.push('"');
    r
}

const PREAMBULE: &str = r##"
#set document(title: none)
#set page(paper: "a4", margin: 40pt)
#set text(font: ("Noto Sans", "Noto Naskh Arabic"), size: 9pt, fill: rgb("#111"))
#set par(leading: 0.5em)
#let gris = rgb("#5b6472")
#let trait-gris = rgb("#d5d9e0")
#let ar(t, taille: 9.5pt, gras: false, couleur: gris) = text(font: "Noto Naskh Arabic", lang: "ar", dir: rtl, size: taille, weight: if gras { "bold" } else { "regular" }, fill: couleur, t)
#let titre(f, a) = block(below: 14pt, grid(columns: (1fr, 1fr),
  text(size: 15pt, weight: "bold", f),
  align(right, ar(a, taille: 16pt, gras: true, couleur: rgb("#111")))))
#let section(f, a) = block(above: 8pt, below: 6pt, width: 100%, fill: rgb("#eef1f5"), inset: (x: 6pt, y: 4pt),
  grid(columns: (1fr, 1fr), align: horizon,
    text(size: 10pt, weight: "bold", f),
    align(right, ar(a, taille: 11pt, gras: true, couleur: rgb("#111")))))
#let ligne(f, v, a) = block(width: 100%, below: 3pt, inset: (bottom: 3pt), stroke: (bottom: 0.5pt + trait-gris),
  grid(columns: (1fr, 1.2fr, 1fr), column-gutter: 4pt,
    text(size: 8.5pt, fill: gris, f),
    text(size: 9.5pt, weight: "bold", v),
    align(right, ar(a))))
"##;

impl Doc {
    fn new() -> Doc {
        Doc { code: PREAMBULE.to_string(), images: Vec::new() }
    }

    fn brut(&mut self, code: &str) {
        self.code.push_str(code);
        self.code.push('\n');
    }

    /// Joint une image lisible ; renvoie son chemin virtuel.
    fn image(&mut self, octets: &[u8]) -> Option<String> {
        if !image_lisible(octets) {
            return None;
        }
        self.images.push(octets.to_vec());
        Some(format!("/img/{}", self.images.len() - 1))
    }

    fn titre(&mut self, cle: &str) {
        self.brut(&format!("#titre({}, {})", s(&fr(cle)), s(&ar(cle))));
    }

    fn section(&mut self, cle: &str) {
        self.brut(&format!("#section({}, {})", s(&fr(cle)), s(&ar(cle))));
    }

    /// Ligne « libellé FR | valeur | libellé AR ».
    fn ligne(&mut self, cle: &str, valeur: &str) {
        self.brut(&format!("#ligne({}, {}, {})", s(&fr(cle)), s(valeur), s(&ar(cle))));
    }

    fn entete(&mut self, agence: &AgenceEntete, droite: &[String]) {
        let logo = agence
            .logo
            .as_deref()
            .and_then(|l| self.image(l))
            .map(|c| {
                format!(
                    "box(width: 70pt, image({}, fit: \"contain\", width: 60pt, height: 40pt)),",
                    s(&c)
                )
            })
            .unwrap_or_default();
        self.brut(&format!(
            "#block(below: 10pt, grid(columns: (1fr, 200pt), stack(dir: ltr, {logo} block[
               #text(size: 13pt, weight: \"bold\", {})\\
               #text(size: 8.5pt, fill: gris, {})]),
             align(right, text(size: 8.5pt, fill: gris, {}))))
             #line(length: 100%, stroke: 1pt + rgb(\"#111\"))
             #v(8pt)",
            s(&agence.raison_sociale),
            s(&format!("{}\n{}", agence.adresse, agence.telephone)),
            s(&droite.join("\n")),
        ));
    }

    fn signatures(
        &mut self,
        client: Option<&[u8]>,
        agence: Option<&[u8]>,
        signe_le: Option<DateTime<Utc>>,
        avec_agence: bool,
    ) {
        let mut cadres = vec![("pdf.signatureLocataire", client)];
        if avec_agence {
            cadres.push(("pdf.signatureLoueur", agence));
        }
        let mut cellules = Vec::new();
        for (cle, image) in cadres {
            let contenu = image
                .and_then(|i| self.image(i))
                .map(|c| format!("image({}, fit: \"contain\", width: 100%, height: 72pt)", s(&c)))
                .unwrap_or_else(|| "[]".into());
            cellules.push(format!(
                "block(breakable: false)[
                   #grid(columns: (1fr, 1fr), text(size: 8.5pt, fill: gris, {}), align(right, ar({}, taille: 9pt)))
                   #block(width: 100%, height: 80pt, stroke: 0.8pt + trait-gris, inset: 4pt, align(center + horizon, {contenu}))]",
                s(&fr(cle)),
                s(&ar(cle)),
            ));
        }
        let colonnes = "(1fr, 1fr)";
        if cellules.len() == 1 {
            cellules.push("[]".into());
        }
        self.brut(&format!(
            "#v(10pt)\n#grid(columns: {colonnes}, column-gutter: 20pt, {})",
            cellules.join(", ")
        ));
        if let Some(d) = signe_le {
            let texte = traduire(Langue::Fr, "pdf.signeLe", &[("date", &date_heure(d))]);
            self.brut(&format!("#text(size: 8pt, fill: gris, {})", s(&texte)));
        }
    }

    /// Schéma du véhicule vu de dessus, avec les dommages pointés et numérotés.
    fn schema(&mut self, dommages: &[Value]) {
        let mut points = String::new();
        for (i, d) in dommages.iter().enumerate() {
            let x = d["x"].as_f64().unwrap_or(0.0) * 110.0 - 6.0;
            let y = d["y"].as_f64().unwrap_or(0.0) * 160.0 - 6.0;
            points.push_str(&format!(
                "place(dx: {x:.2}pt, dy: {y:.2}pt, circle(radius: 6pt, fill: rgb(\"#d62828\"), align(center + horizon, text(size: 7pt, weight: \"bold\", fill: white, \"{}\")))),\n",
                i + 1
            ));
        }
        self.brut(&format!(
            "#align(center, block(breakable: false, width: 110pt, height: 160pt, below: 10pt, {{
               place(rect(width: 110pt, height: 160pt, radius: 30pt, stroke: 1.2pt + rgb(\"#333\")))
               place(dx: 14pt, dy: 32pt, rect(width: 82pt, height: 30pt, radius: 6pt, stroke: 0.8pt + rgb(\"#888\")))
               place(dx: 14pt, dy: 110pt, rect(width: 82pt, height: 22pt, radius: 6pt, stroke: 0.8pt + rgb(\"#888\")))
               {}
             }}))",
            points.replace(",\n", "\n")
        ));
    }

    fn liste_dommages(&mut self, dommages: &[Value]) {
        if dommages.is_empty() {
            return self.ligne("pdf.dommages", &fr("pdf.aucunDommage"));
        }
        let texte: Vec<String> = dommages
            .iter()
            .enumerate()
            .map(|(i, d)| {
                let description = d["description"]
                    .as_str()
                    .filter(|x| !x.is_empty())
                    .map(|x| format!(" : {x}"))
                    .unwrap_or_default();
                format!(
                    "{}. {} — {}{description}",
                    i + 1,
                    d["zone"].as_str().unwrap_or(""),
                    d["type"].as_str().unwrap_or("")
                )
            })
            .collect();
        self.ligne("pdf.dommages", &texte.join("\n"));
    }

    /// Compile le document. Si une image fait échouer la compilation, le PDF est refait
    /// sans images (comme pdfkit, qui ignorait une image illisible).
    fn terminer(self) -> Result<Vec<u8>, String> {
        match compiler(&self.code, &self.images) {
            Ok(pdf) => Ok(pdf),
            Err(e) if !self.images.is_empty() => {
                tracing::warn!("PDF refait sans images : {e}");
                compiler(&self.code, &vec![PNG_VIDE.to_vec(); self.images.len()])
            }
            Err(e) => Err(e),
        }
    }
}

/// PNG transparent de 1 × 1 pixel, en remplacement d'une image illisible.
const PNG_VIDE: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 11, 73, 68, 65, 84, 120, 156, 99, 96, 0, 2, 0, 0, 5, 0, 1,
    122, 94, 171, 63, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

/// Compile du code Typst en PDF. Les avertissements de police manquante sont des erreurs.
pub fn compiler(code: &str, images: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let monde = Monde {
        principal: Source::new(fichier("/main.typ"), code.to_string()),
        images: images
            .iter()
            .enumerate()
            .map(|(i, o)| (fichier(&format!("/img/{i}")), Bytes::new(o.clone())))
            .collect(),
    };
    let resultat = typst::compile::<PagedDocument>(&monde);
    if let Some(w) = resultat.warnings.iter().find(|w| w.message.contains("font")) {
        return Err(w.message.to_string());
    }
    let doc = resultat
        .output
        .map_err(|e| e.iter().map(|d| d.message.to_string()).collect::<Vec<_>>().join(" ; "))?;
    typst_pdf::pdf(&doc, &typst_pdf::PdfOptions::default())
        .map_err(|e| e.iter().map(|d| d.message.to_string()).collect::<Vec<_>>().join(" ; "))
}

// ---- Formats ----------------------------------------------------------------------------------

fn fr(cle: &str) -> String {
    traduire(Langue::Fr, cle, &[])
}

fn ar(cle: &str) -> String {
    traduire(Langue::Ar, cle, &[])
}

/// Nombre groupé par milliers avec des espaces (« 12 500 »).
pub fn milliers(n: i64) -> String {
    let chiffres = n.unsigned_abs().to_string();
    let mut r = String::new();
    for (i, c) in chiffres.chars().enumerate() {
        if i > 0 && (chiffres.len() - i).is_multiple_of(3) {
            r.push(' ');
        }
        r.push(c);
    }
    if n < 0 { format!("-{r}") } else { r }
}

/// Montant en dinars : « 12 500 DA ».
pub fn dzd(n: i64) -> String {
    format!("{} DA", milliers(n))
}

/// « 25/12/2026 10:30 » à l'heure d'Alger.
pub fn date_heure(d: DateTime<Utc>) -> String {
    d.with_timezone(&fuseau_alger()).format("%d/%m/%Y %H:%M").to_string()
}

/// « 2026-12-25 » → « 25/12/2026 ».
pub fn date_courte(d: NaiveDate) -> String {
    d.format("%d/%m/%Y").to_string()
}

// ---- Documents --------------------------------------------------------------------------------

pub struct AgenceEntete {
    pub raison_sociale: String,
    pub adresse: String,
    pub telephone: String,
    pub logo: Option<Vec<u8>>,
}

pub struct AgenceLegale {
    pub entete: AgenceEntete,
    pub nif: String,
    pub registre_commerce: String,
    pub agrement: Option<String>,
}

impl AgenceLegale {
    fn mentions(&self) -> Vec<String> {
        let mut m = vec![
            format!("{} : {}", fr("pdf.nif"), self.nif),
            format!("{} : {}", fr("pdf.rc"), self.registre_commerce),
        ];
        if let Some(a) = &self.agrement {
            m.push(format!("{} : {a}", fr("pdf.agrement")));
        }
        m
    }
}

pub struct Client {
    pub nom: String,
    pub telephone: String,
    pub date_naissance: Option<NaiveDate>,
    pub permis: Option<String>,
}

pub struct VehiculeContrat {
    pub libelle: String,
    pub immatriculation: String,
    pub categorie: String,
    pub km_inclus_par_jour: Option<i64>,
}

pub struct EtatDepart {
    pub kilometrage: i64,
    pub carburant: i64,
    pub dommages: Vec<Value>,
}

pub struct Signatures {
    pub client: Option<Vec<u8>>,
    pub agence: Option<Vec<u8>>,
    pub signe_le: Option<DateTime<Utc>>,
}

pub struct DonneesContrat {
    pub numero: String,
    pub agence: AgenceLegale,
    pub client: Client,
    pub vehicule: VehiculeContrat,
    pub debut: DateTime<Utc>,
    pub fin: DateTime<Utc>,
    pub lieu_depart: String,
    pub lieu_retour: String,
    /// `detail_prix` de la réservation (JSON en camelCase).
    pub detail_prix: Value,
    pub prix_total: i64,
    pub caution: i64,
    pub politique: String,
    pub etat_depart: Option<EtatDepart>,
    pub signatures: Signatures,
}

pub fn contrat(d: &DonneesContrat) -> Result<Vec<u8>, String> {
    let mut doc = Doc::new();
    doc.entete(&d.agence.entete, &d.agence.mentions());
    doc.titre("pdf.contratTitre");
    doc.ligne("pdf.numero", &d.numero);

    doc.section("pdf.locataire");
    doc.ligne("commun.nom", &d.client.nom);
    doc.ligne("commun.telephone", &d.client.telephone);
    if let Some(n) = d.client.date_naissance {
        doc.ligne("commun.dateNaissance", &date_courte(n));
    }
    if let Some(p) = &d.client.permis {
        doc.ligne("pdf.permis", p);
    }

    doc.section("pdf.vehicule");
    doc.ligne(
        "pdf.vehicule",
        &format!(
            "{} ({})",
            d.vehicule.libelle,
            fr(&format!("categories.{}", d.vehicule.categorie))
        ),
    );
    doc.ligne("pdf.immatriculation", &d.vehicule.immatriculation);
    doc.ligne(
        "pdf.kmInclus",
        &match d.vehicule.km_inclus_par_jour {
            None => fr("pdf.illimite"),
            Some(km) => traduire(Langue::Fr, "pdf.parJour", &[("km", &km.to_string())]),
        },
    );

    doc.section("pdf.periode");
    doc.ligne("pdf.depart", &date_heure(d.debut));
    doc.ligne("pdf.retour", &date_heure(d.fin));
    doc.ligne("pdf.lieuDepart", &d.lieu_depart);
    doc.ligne("pdf.lieuRetour", &d.lieu_retour);

    doc.section("pdf.prix");
    let p = &d.detail_prix;
    if p.is_object() {
        let n = |k: &str| p[k].as_i64().unwrap_or(0);
        doc.ligne(
            "pdf.prix",
            &format!(
                "{} × {} = {}",
                traduire(Langue::Fr, "commun.jours", &[("n", &n("jours").to_string())]),
                dzd(n("prixJourApplique")),
                dzd(n("sousTotalLocation"))
            ),
        );
        let options: Vec<String> = p["options"]
            .as_array()
            .map(|l| {
                l.iter()
                    .map(|o| {
                        format!(
                            "{} : {}",
                            fr(&format!("options.{}", o["code"].as_str().unwrap_or(""))),
                            dzd(o["montant"].as_i64().unwrap_or(0))
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !options.is_empty() {
            doc.ligne("pdf.options", &options.join("\n"));
        }
    }
    doc.ligne("commun.total", &dzd(d.prix_total));
    doc.ligne("pdf.caution", &dzd(d.caution));
    doc.ligne(
        "pdf.politiqueAnnulation",
        &format!(
            "{} — {}",
            fr(&format!("politiques.{}", d.politique)),
            fr(&format!("politiques.{}_detail", d.politique))
        ),
    );

    if let Some(e) = &d.etat_depart {
        doc.section("pdf.etatDesLieuxTitre");
        doc.ligne("pdf.kilometrage", &format!("{} km", milliers(e.kilometrage)));
        doc.ligne(
            "pdf.carburant",
            &traduire(Langue::Fr, "pdf.huitiemes", &[("n", &e.carburant.to_string())]),
        );
        doc.liste_dommages(&e.dommages);
    }

    doc.section("pdf.conditions");
    doc.brut(&format!(
        "#par(justify: true, text(size: 8.5pt, fill: rgb(\"#222\"), {}))\n#v(4pt)\n#align(right, ar({}, couleur: rgb(\"#222\")))",
        s(&fr("pdf.conditionsTexte")),
        s(&ar("pdf.conditionsTexte"))
    ));
    doc.signatures(
        d.signatures.client.as_deref(),
        d.signatures.agence.as_deref(),
        d.signatures.signe_le,
        true,
    );
    let genere = traduire(Langue::Fr, "pdf.genereLe", &[("date", &date_heure(Utc::now()))]);
    doc.brut(&format!("#v(1fr)\n#align(right, text(size: 7pt, fill: gris, {}))", s(&genere)));
    doc.terminer()
}

pub struct Entreprise {
    pub raison_sociale: String,
    pub adresse: Option<String>,
    pub nif: Option<String>,
    pub nis: Option<String>,
    pub registre_commerce: Option<String>,
    pub article_imposition: Option<String>,
}

pub struct LigneFacture {
    pub cle: String,
    pub detail: String,
    pub montant: i64,
}

pub struct DonneesFacture {
    pub numero: String,
    pub emise_le: DateTime<Utc>,
    pub code_reservation: String,
    pub agence: AgenceLegale,
    pub client: Client,
    pub entreprise: Option<Entreprise>,
    pub vehicule: String,
    pub debut: DateTime<Utc>,
    pub fin: DateTime<Utc>,
    pub lignes: Vec<LigneFacture>,
    pub total: i64,
    pub deja_paye: i64,
}

/// Facture bilingue (4.9) : lignes de prestation, total, déjà encaissé, reste à payer.
pub fn facture(d: &DonneesFacture) -> Result<Vec<u8>, String> {
    let mut doc = Doc::new();
    doc.entete(&d.agence.entete, &d.agence.mentions());
    doc.titre("pdf.factureTitre");
    doc.ligne("pdf.numeroFacture", &d.numero);
    doc.ligne("pdf.dateFacture", &date_heure(d.emise_le));
    doc.ligne("pdf.numero", &d.code_reservation);
    if let Some(e) = &d.entreprise {
        doc.section("pdf.factureA");
        doc.ligne("pdf.client", &e.raison_sociale);
        for (cle, v) in [
            ("commun.adresse", &e.adresse),
            ("pdf.nif", &e.nif),
            ("pdf.nis", &e.nis),
            ("pdf.rc", &e.registre_commerce),
            ("pdf.ai", &e.article_imposition),
        ] {
            if let Some(v) = v.as_deref().filter(|v| !v.is_empty()) {
                doc.ligne(cle, v);
            }
        }
        doc.ligne("pdf.conducteur", &format!("{} — {}", d.client.nom, d.client.telephone));
    } else {
        doc.section("pdf.client");
        doc.ligne("commun.nom", &d.client.nom);
        doc.ligne("commun.telephone", &d.client.telephone);
    }
    doc.section("pdf.designation");
    doc.ligne(
        "pdf.vehicule",
        &format!("{} — {} / {}", d.vehicule, date_heure(d.debut), date_heure(d.fin)),
    );
    for l in &d.lignes {
        let detail = if l.detail.is_empty() { String::new() } else { format!("{} — ", l.detail) };
        doc.ligne(&l.cle, &format!("{detail}{}", dzd(l.montant)));
    }
    doc.section("pdf.totalAPayer");
    doc.ligne("pdf.totalAPayer", &dzd(d.total));
    doc.ligne("pdf.dejaPaye", &dzd(d.deja_paye));
    doc.ligne("pdf.resteAPayer", &dzd((d.total - d.deja_paye).max(0)));
    doc.brut(&format!(
        "#v(12pt)\n#grid(columns: (1fr, 1fr), text(size: 8.5pt, fill: gris, {}), align(right, ar({}, taille: 9pt)))
         #v(12pt)\n#grid(columns: (1fr, 1fr), text(size: 10pt, weight: \"bold\", {}), align(right, ar({}, taille: 11pt, gras: true, couleur: rgb(\"#111\"))))",
        s(&fr("pdf.mentionsFacture")),
        s(&ar("pdf.mentionsFacture")),
        s(&fr("pdf.merci")),
        s(&ar("pdf.merci")),
    ));
    doc.terminer()
}

pub struct FraisRetour {
    pub km_supplementaires: i64,
    pub montant_km: i64,
    pub huitiemes_manquants: i64,
    pub montant_carburant: i64,
    pub jours_retard: i64,
    pub montant_retard: i64,
    pub montant_dommages: i64,
    pub total: i64,
}

impl FraisRetour {
    /// Lit `frais_retour` (JSON en camelCase).
    pub fn depuis(v: &Value) -> Option<FraisRetour> {
        let n = |k: &str| v[k].as_i64().unwrap_or(0);
        v.is_object().then(|| FraisRetour {
            km_supplementaires: n("kmSupplementaires"),
            montant_km: n("montantKm"),
            huitiemes_manquants: n("huitiemesManquants"),
            montant_carburant: n("montantCarburant"),
            jours_retard: n("joursRetard"),
            montant_retard: n("montantRetard"),
            montant_dommages: n("montantDommages"),
            total: n("total"),
        })
    }
}

pub struct Photo {
    pub image: Vec<u8>,
    pub pris_le: Option<DateTime<Utc>>,
}

pub struct DonneesEtatDesLieux {
    pub numero_reservation: String,
    pub depart: bool,
    pub agence: AgenceEntete,
    pub client: Client,
    pub vehicule: String,
    pub kilometrage: i64,
    pub carburant: i64,
    pub dommages: Vec<Value>,
    pub observations: Option<String>,
    pub photos: Vec<Photo>,
    pub frais: Option<FraisRetour>,
    pub signature_client: Option<Vec<u8>>,
    pub signe_le: Option<DateTime<Utc>>,
}

pub fn etat_des_lieux(d: &DonneesEtatDesLieux) -> Result<Vec<u8>, String> {
    let mut doc = Doc::new();
    doc.entete(&d.agence, &[format!("{} {}", fr("pdf.numero"), d.numero_reservation)]);
    doc.titre("pdf.etatDesLieuxTitre");
    doc.ligne("pdf.locataire", &format!("{} — {}", d.client.nom, d.client.telephone));
    doc.ligne("pdf.vehicule", &d.vehicule);
    doc.ligne(
        if d.depart { "pdf.depart" } else { "pdf.retour" },
        &d.signe_le.map(date_heure).unwrap_or_else(|| "—".into()),
    );
    doc.ligne("pdf.kilometrage", &format!("{} km", milliers(d.kilometrage)));
    doc.ligne(
        "pdf.carburant",
        &traduire(Langue::Fr, "pdf.huitiemes", &[("n", &d.carburant.to_string())]),
    );

    doc.section("pdf.dommages");
    doc.schema(&d.dommages);
    doc.liste_dommages(&d.dommages);
    if let Some(o) = d.observations.as_deref().filter(|o| !o.is_empty()) {
        doc.ligne("pdf.observations", o);
    }

    if let Some(f) = &d.frais {
        let jours = traduire(Langue::Fr, "commun.jours", &[("n", &f.jours_retard.to_string())]);
        doc.section("pdf.fraisRetour");
        doc.ligne(
            "pdf.kmSupplementaires",
            &format!("{} km — {}", f.km_supplementaires, dzd(f.montant_km)),
        );
        doc.ligne(
            "pdf.carburantManquant",
            &format!("{}/8 — {}", f.huitiemes_manquants, dzd(f.montant_carburant)),
        );
        doc.ligne("pdf.retard", &format!("{jours} — {}", dzd(f.montant_retard)));
        doc.ligne("pdf.dommages", &dzd(f.montant_dommages));
        doc.ligne("commun.total", &dzd(f.total));
    }

    let photos: Vec<String> = d
        .photos
        .iter()
        .take(9)
        .filter_map(|p| {
            let chemin = doc.image(&p.image)?;
            let date = p.pris_le.map(date_heure).unwrap_or_default();
            Some(format!(
                "block(breakable: false)[#image({}, fit: \"contain\", width: 100%, height: 120pt) #text(size: 7pt, fill: gris, {})]",
                s(&chemin),
                s(&date)
            ))
        })
        .collect();
    if !photos.is_empty() {
        doc.section("pdf.observations");
        doc.brut(&format!(
            "#grid(columns: (1fr, 1fr, 1fr), column-gutter: 10pt, row-gutter: 10pt, {})",
            photos.join(", ")
        ));
    }
    doc.signatures(d.signature_client.as_deref(), None, d.signe_le, false);
    doc.terminer()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agence() -> AgenceLegale {
        AgenceLegale {
            entete: AgenceEntete {
                raison_sociale: "Yemma Gouraya \"Location\"".into(),
                adresse: "Rue de la Liberté, Béjaïa".into(),
                telephone: "+213550000000".into(),
                logo: Some(PNG_VIDE.to_vec()),
            },
            nif: "123456789012345".into(),
            registre_commerce: "RC-06/00-1".into(),
            agrement: None,
        }
    }

    fn client() -> Client {
        Client {
            nom: "Lina Amrani".into(),
            telephone: "+213550112233".into(),
            date_naissance: NaiveDate::from_ymd_opt(1990, 1, 1),
            permis: Some("P-1 (01/01/2015)".into()),
        }
    }

    #[test]
    fn formats() {
        assert_eq!(dzd(1_234_567), "1 234 567 DA");
        assert_eq!(dzd(-500), "-500 DA");
        assert_eq!(milliers(1000), "1 000");
        assert_eq!(s("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
    }

    #[test]
    fn contrat_bilingue() {
        let d = DonneesContrat {
            numero: "2026-00001".into(),
            agence: agence(),
            client: client(),
            vehicule: VehiculeContrat {
                libelle: "Renault Clio 2022".into(),
                immatriculation: "12345 106 06".into(),
                categorie: "citadine".into(),
                km_inclus_par_jour: Some(250),
            },
            debut: Utc::now(),
            fin: Utc::now(),
            lieu_depart: "Agence centre — Rue de la Liberté".into(),
            lieu_retour: "Aéroport".into(),
            detail_prix: json!({ "jours": 3, "prixJourApplique": 5000, "sousTotalLocation": 15000,
                                 "options": [{ "code": "siegeBebe", "montant": 1500 }] }),
            prix_total: 16_500,
            caution: 40_000,
            politique: "moderee".into(),
            etat_depart: Some(EtatDepart {
                kilometrage: 40_000,
                carburant: 6,
                dommages: vec![json!({ "zone": "avant", "type": "rayure", "x": 0.5, "y": 0.1 })],
            }),
            signatures: Signatures {
                client: Some(PNG_VIDE.to_vec()),
                agence: Some(b"pas une image".to_vec()),
                signe_le: Some(Utc::now()),
            },
        };
        let pdf = contrat(&d).unwrap();
        assert!(pdf.starts_with(b"%PDF"));
        // Pour relire le document : LVB_PDF_SORTIE=chemin/contrat.pdf cargo test --lib pdf
        if let Some(chemin) = std::env::var_os("LVB_PDF_SORTIE") {
            std::fs::write(chemin, &pdf).unwrap();
        }
    }

    #[test]
    fn facture_et_etat_des_lieux() {
        let f = DonneesFacture {
            numero: "F-2026-00001".into(),
            emise_le: Utc::now(),
            code_reservation: "BJ-ABC123".into(),
            agence: agence(),
            client: client(),
            entreprise: Some(Entreprise {
                raison_sociale: "Cevital".into(),
                adresse: None,
                nif: Some("123456789012345".into()),
                nis: None,
                registre_commerce: None,
                article_imposition: None,
            }),
            vehicule: "Renault Clio (12345 106 06)".into(),
            debut: Utc::now(),
            fin: Utc::now(),
            lignes: vec![LigneFacture {
                cle: "pdf.location".into(),
                detail: "".into(),
                montant: 9000,
            }],
            total: 9000,
            deja_paye: 4000,
        };
        assert!(facture(&f).unwrap().starts_with(b"%PDF"));
        let e = DonneesEtatDesLieux {
            numero_reservation: "BJ-ABC123".into(),
            depart: false,
            agence: agence().entete,
            client: client(),
            vehicule: "Renault Clio — 12345 106 06".into(),
            kilometrage: 41_000,
            carburant: 4,
            dommages: vec![],
            observations: Some("RAS".into()),
            photos: vec![Photo { image: PNG_VIDE.to_vec(), pris_le: Some(Utc::now()) }],
            frais: FraisRetour::depuis(&json!({ "kmSupplementaires": 10, "total": 500 })),
            signature_client: None,
            signe_le: None,
        };
        assert!(etat_des_lieux(&e).unwrap().starts_with(b"%PDF"));
    }
}
