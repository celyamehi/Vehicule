ALTER TABLE "codes_otp" ALTER COLUMN "telephone" DROP NOT NULL;--> statement-breakpoint
ALTER TABLE "utilisateurs" ALTER COLUMN "telephone" DROP NOT NULL;--> statement-breakpoint
ALTER TABLE "codes_otp" ADD COLUMN "email" text;--> statement-breakpoint
ALTER TABLE "codes_otp" ADD COLUMN "ip" text;--> statement-breakpoint
ALTER TABLE "utilisateurs" ADD COLUMN "telephone_contact" text;--> statement-breakpoint
ALTER TABLE "utilisateurs" ADD COLUMN "google_sub" text;--> statement-breakpoint
CREATE INDEX "codes_otp_email_idx" ON "codes_otp" USING btree ("email","created_at");--> statement-breakpoint
CREATE INDEX "codes_otp_ip_idx" ON "codes_otp" USING btree ("ip","created_at");--> statement-breakpoint
CREATE UNIQUE INDEX "utilisateurs_google_sub_uq" ON "utilisateurs" USING btree ("google_sub");--> statement-breakpoint
ALTER TABLE "codes_otp" ADD CONSTRAINT "codes_otp_destinataire" CHECK (num_nonnulls("codes_otp"."telephone", "codes_otp"."email") = 1);--> statement-breakpoint
ALTER TABLE "utilisateurs" ADD CONSTRAINT "utilisateurs_telephone_contact_format" CHECK ("utilisateurs"."telephone_contact" ~ '^\+[0-9]{8,15}$');--> statement-breakpoint
ALTER TABLE "utilisateurs" ADD CONSTRAINT "utilisateurs_identifiant" CHECK (num_nonnulls("utilisateurs"."telephone", "utilisateurs"."email", "utilisateurs"."google_sub") > 0);--> statement-breakpoint
-- L'e-mail devient un identifiant de connexion (D45) : ceux saisis jusqu'ici dans le profil
-- n'ont jamais été vérifiés, on les efface pour qu'aucun ne permette d'entrer dans un compte.
UPDATE "utilisateurs" SET "email" = NULL WHERE "email" IS NOT NULL;
