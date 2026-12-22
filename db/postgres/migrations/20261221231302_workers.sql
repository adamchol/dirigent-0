-- openmig:generated

-- Create table "dirigent"."worker_grants"
CREATE TABLE "dirigent"."worker_grants" ("proof" text NOT NULL, "owner" text NOT NULL, "shared" boolean NOT NULL, "expires" timestamp with time zone NOT NULL, CONSTRAINT "worker_grants_pkey" PRIMARY KEY ("proof"));
-- Create table "dirigent"."workers"
CREATE TABLE "dirigent"."workers" ("id" uuid NOT NULL, "owner" text NOT NULL, "name" text NOT NULL, "credential" text NOT NULL, "shared" boolean NOT NULL, "draining" boolean DEFAULT false NOT NULL, "expires" timestamp with time zone, CONSTRAINT "workers_pkey" PRIMARY KEY ("id"));
-- Add column "execution" to table "dirigent"."sessions"
ALTER TABLE "dirigent"."sessions" ADD COLUMN "execution" jsonb;
-- Add column "resume_worker" to table "dirigent"."sessions"
ALTER TABLE "dirigent"."sessions" ADD COLUMN "resume_worker" boolean DEFAULT false NOT NULL;
-- Create index "workers_credential" on "dirigent"."workers"
CREATE UNIQUE INDEX "workers_credential" ON "dirigent"."workers" USING btree ("credential");
-- Grant on table "dirigent"."worker_grants" to "dirigent_control"
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE "dirigent"."worker_grants" TO "dirigent_control";
-- Grant on table "dirigent"."workers" to "dirigent_control"
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE "dirigent"."workers" TO "dirigent_control";
