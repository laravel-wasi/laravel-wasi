CREATE TABLE IF NOT EXISTS "migrations" ("id" integer primary key autoincrement not null, "migration" varchar not null, "batch" integer not null);
CREATE TABLE users (id INTEGER PRIMARY KEY, email VARCHAR(255) NOT NULL);
CREATE INDEX users_email_index ON users (email);
INSERT INTO migrations VALUES(1,'2026_01_01_000000_create_users_table',1);
INSERT INTO migrations VALUES(2,'2026_01_02_000000_index_users_email',1);
