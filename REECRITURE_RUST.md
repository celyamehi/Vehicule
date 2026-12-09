# Réécriture de l'API en Rust

Décision D47 (demande du porteur de projet) : la partie « logiciel », c'est-à-dire l'API NestJS
de `packages/api`, est réécrite en Rust. Les trois interfaces (Next.js / React) ne changent pas.

## Principe : remplacer sans rien casser

1. **Même contrat.** L'API Rust sert exactement les mêmes routes `/api/v1/...`. Elle reçoit et
   renvoie le même JSON (noms de champs en camelCase, montants entiers en DZD, dates ISO). Les
   erreurs gardent le même format `{ code, message, details }`, avec les messages traduits. Les
   interfaces et `packages/ui` ne voient donc aucune différence.
2. **Même base.** Le schéma PostgreSQL reste celui de `packages/db`, avec ses migrations SQL
   `0000` à `0010` et sa contrainte `pas_de_chevauchement`. Le Rust lit et écrit les mêmes
   tables ; il ne crée pas de deuxième schéma.
3. **Mêmes jetons.** Les jetons d'accès sont des JWT HS256 signés avec le même `JWT_SECRET` et le
   même contenu (`sub`). Les jetons de rafraîchissement sont gardés dans la même table. Une
   session ouverte avec l'ancienne API reste donc valable avec la nouvelle.
4. **Mêmes tests.** Les tests HTTP actuels de `packages/api/test` servent de **tests de contrat** :
   on les lance aussi contre le serveur Rust. Une partie est terminée seulement quand ses tests
   passent contre les deux serveurs.
5. **Bascule partie par partie.** Tant que tout n'était pas porté, l'API NestJS restait celle qui
   était en service. Depuis la partie 10, l'API Rust de `services/api-rs` est la seule API.

## Outils choisis

| Besoin                    | Bibliothèque Rust                                             |
| ------------------------- | ------------------------------------------------------------- |
| Serveur HTTP              | `axum` + `tokio` + `tower-http` (CORS, traces)                |
| PostgreSQL                | `sqlx` (requêtes SQL vérifiées, pool de connexions)           |
| Validation des entrées    | `serde` + `validator` (équivalent des schémas Zod)            |
| Jetons                    | `jsonwebtoken` (HS256, compatible NestJS)                     |
| Google                    | `jsonwebtoken` + clés publiques Google (JWKS) mises en cache  |
| E-mail                    | `lettre` (SMTP)                                               |
| Stockage S3 (URL signées) | `rust-s3` ou `aws-sdk-s3`                                     |
| Temps réel                | `socketioxide` (compatible avec le client Socket.IO actuel)   |
| PDF                       | `typst` ou génération HTML → PDF (voir « Points difficiles ») |
| Expiration des demandes   | tâche `tokio` périodique (plus besoin de Redis / BullMQ)      |
| Configuration             | variables d'environnement, mêmes noms que `.env.example`      |
| Traductions               | fichiers JSON exportés depuis `@lvb/shared` au build          |

## Ordre des parties

| #   | Partie                                                                   | Routes | Taille NestJS |
| --- | ------------------------------------------------------------------------ | -----: | ------------: |
| 0   | Socle : config, base, erreurs traduites, `/sante`, garde JWT, agence     |      2 |   ~400 lignes |
| 1   | **Connexion** : méthodes, code e-mail, code SMS, Google, rafraîchir      |      8 |   ~550 lignes |
| 2   | Profil (`/moi`), fichiers (URL signées), catégories                      |     ~8 |   ~250 lignes |
| 3   | Recherche publique et fiches véhicules/agences                           |     ~6 |   ~480 lignes |
| 4   | **Réservations** (client et agence), expiration, anti-double réservation |    ~20 | ~1 400 lignes |
| 5   | Agence : flotte, entretiens, équipe, paramètres                          |    ~30 | ~1 200 lignes |
| 6   | Caisse, finances, clients entreprises                                    |    ~25 | ~1 100 lignes |
| 7   | Documents et PDF (contrat, état des lieux, factures)                     |    ~10 |   ~960 lignes |
| 8   | Avis, messagerie, temps réel, notifications                              |    ~10 |   ~560 lignes |
| 9   | Back-office administrateur                                               |    ~10 |   ~380 lignes |
| 10  | Bascule : le Rust devient l'API en service, NestJS est retiré            |      — |             — |

En tout, environ 120 routes et 7 500 lignes de TypeScript. Les règles métier pures de
`@lvb/shared` (prix, cautions, états) sont portées en Rust avec leurs tests.

## Points difficiles (connus dès le départ)

- **PDF en arabe.** Le texte arabe s'écrit de droite à gauche et ses lettres changent de forme
  selon leur place. `pdfkit` le gère aujourd'hui ; en Rust, la solution la plus sûre est `typst`
  (bonne prise en charge de l'arabe). Cette partie (7) sera validée sur de vrais documents avant
  la bascule.
- **Double maintenance des types.** Les interfaces utilisent les types de `@lvb/shared`. Le Rust
  doit renvoyer exactement les mêmes formes : les tests de contrat sont là pour l'empêcher de
  diverger.
- **Temps.** Ce n'est pas un petit chantier : compter plusieurs semaines de travail, partie par
  partie, avec une validation à chaque étape.

- **Réservations simultanées** : deux insertions sur le même créneau peuvent provoquer un
  blocage mutuel PostgreSQL (`40P01`) au lieu de la violation `23P01`. Comme NestJS, l'API Rust
  doit réessayer l'insertion hors transaction et répondre `VEHICULE_INDISPONIBLE` sinon
  (`erreurs::est_blocage_mutuel`).

## Ce que ça apporte

- Moins de mémoire et un démarrage quasi instantané : utile pour les hébergeurs gratuits, qui
  limitent la mémoire et mettent les services en veille.
- Un seul binaire, sans Node ni `node_modules` sur le serveur.
- Plus besoin de Redis pour l'expiration des demandes.

## Avancement

| Partie                | État                                                                                                                                                                                                                                                    |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0. Socle              | Fait : config, erreurs traduites, validation, garde d'accès, `/sante`, `/categories`                                                                                                                                                                    |
| 1. Connexion          | Fait : `/auth/*` (e-mail, SMS, Google, rafraîchir, déconnexion), `GET /moi`                                                                                                                                                                             |
| 2. Profil et fichiers | Fait : `PATCH /moi`, `/moi/documents`, `/moi/notifications`, `/fichiers/televersement` (URL signées S3)                                                                                                                                                 |
| 3. Recherche          | Fait : `/recherche`, `/vehicules/:id`, `/vehicules/:id/prix`, `/agences/page/:slug` ; règles de prix portées avec leurs tests                                                                                                                           |
| 4. Réservations       | Fait : 19 routes client et agence, expiration toutes les 30 s, règles de réservation portées avec leurs tests, diffusions temps réel                                                                                                                    |
| 5. Agence             | Fait : inscription, paramètres, tableau de bord, planning, points de retrait, équipe, journal, clients, flotte, tarifs, entretiens. Outils génériques : `schema.rs` (validation déclarative) et `table.rs` (écriture par `jsonb_populate_record`) ; D48 |
| 6. Caisse et finances | Fait : dépenses, caisse, statistiques véhicules, amendes (conducteur responsable), export Excel (`rust_xlsxwriter`), clients entreprises                                                                                                                |
| 7. Documents et PDF   | Fait : états des lieux, signature du contrat (PDF figé + empreinte SHA-256), facture numérotée ; PDF bilingue français/arabe avec `typst` et les polices Noto embarquées (`polices/`)                                                                   |
| 8. Avis et messagerie | Fait : avis (règle 6.3.9), modération, messagerie client ↔ agence ; temps réel Socket.IO (`socketioxide`, canaux `agence:{id}` et `utilisateur:{id}`)                                                                                                   |
| 9. Back-office        | Fait : agences (validation, suspension, commission), réservations, documents d'identité, comptes, statistiques                                                                                                                                          |
| 10. Bascule           | Fait : l'API Rust est l'API en service (`pnpm api`), `packages/api` (NestJS) et Redis sont retirés ; D49                                                                                                                                                |

## Compiler et lancer

Sous Windows : Rust (`rustup`, chaîne `x86_64-pc-windows-msvc`) et les outils C++ de Visual
Studio (charge de travail « Développement Desktop en C++ »). Sous Linux : `rustup` suffit.

```bash
cd services/api-rs
cargo test                      # tests unitaires + tests de contrat (base DATABASE_URL_TEST)
PORT=4100 cargo run             # API Rust sur http://localhost:4100/api/v1 (lit le .env racine)
```

Les tests de contrat (`tests/*.rs`) ont besoin d'une base PostgreSQL migrée
(`pnpm --filter @lvb/db db:migrer -- --test`) ; sans base, ils sont sautés en local et échouent
en CI. Après une modification des traductions de `@lvb/shared`, relancer
`node services/api-rs/scripts/exporter-traductions.mjs` (la CI vérifie que le fichier est à jour).
