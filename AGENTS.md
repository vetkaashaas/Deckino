# Deckino

Repo-wide rules. Subprojects add their own notes in `Deckino.App/AGENTS.md` etc. Colours, type and logos for the app
and the website: `STYLEGUIDE.md`.

## Git

- Never commit unless the user explicitly asks to commit the current changes.
- When asked, commit directly to `main`. Do not create feature branches.
- After committing, push to `origin` (`git push origin main`).
- Being asked to commit and push also means the user has tested the work locally and is happy to move on:
  tick every phase it completes in the Development Sequence of `AppPlan.md` (with the date) in the same commit.

## Local services

- Local infrastructure (databases etc.) runs in Docker containers, one `docker run` each.
  Don't install services natively, and don't add Docker Compose. If Docker Desktop (or the `pg17` container) isn't running, you may start it yourself.
- PostgreSQL for Deckino.Api: the `pg17` container on port 25432, user `postgres` (dev db `deckino`, E2E db
  `deckino_e2e`, both created on API startup).

- Windows reserves ports 5058–5657 and 5983–6082 (Hyper-V; `netsh interface ipv4 show excludedportrange protocol=tcp`), so the API uses 5880 (dev) and 5890 (E2E), and the Vite dev server 5870.

## Web platform

- Dev: F5 in Visual Studio, or `dotnet run --project Deckino.Api`. The "http" launch profile also starts Vite
  (`npm run dev`, port 5870, via SpaProxy) and opens the site; Vite proxies `/api` back to the API.
- API contract: every Debug build of `Deckino.Api` writes `openapi/deckino.json` (Release/Docker builds don't).
  `npm run gen:api` in `Deckino.App` and `Deckino.Web` turns it into their `generated.ts`, and `npm run typecheck`
  runs it first, so an API change that breaks a client fails its typecheck. Commit the spec and both `generated.ts`
  with the API change. The clients' calls (`getJson`, `send`/`sendJson`) are typed by path from it, bodies and
  answers both, and their API types are aliases of the generated ones: don't hand-write request or response shapes
  or pass a type argument. What the spec can't see from an endpoint's signature (a body read by hand, a response the
  auth handler writes) gets `.Accepts<T>()`/`.Produces<T>()`, and a field a client may leave out gets `= null`.
  A fixed set of codes (finish, condition, currency) is an enum in `Deckino.Api/Data/Codes.cs`, sent and stored as
  its code, so the spec lists the values; entities keep the code string.
- E2E: `npm run e2e` in `Deckino.Web` builds the site, starts the API on the E2E db, and writes
  `e2e-results/report` and `e2e-results/screenshots`. `BASE_URL=https://… npm run e2e` runs the same
  tests against a deployment.
- Deploy: pushing to `main` deploys. Railway's "Deckino Web" service follows the GitHub repo's `main` branch and
  builds the `Dockerfile` (`railway.json`); "Deckino Db" is the database (Railway project "Deckino").
  Production: https://deckino.com (www.deckino.com redirects there; https://deckino-production.up.railway.app also
  still serves it).
- App E2E: `.\scripts\app-e2e.ps1 -Build` builds the E2E APK, starts the E2E API and the Android emulator, and runs
  the Maestro flows in `Deckino.App/.maestro`; screenshots and reports land in `Deckino.App/e2e-results/maestro`.
  Running the app on the phone or the emulator (the emulator needs `-port 5680` on this PC): `Deckino.App/AGENTS.md`.
- Toolbox: `Deckino.Tools`, Rust with GPUI (see `Deckino.Tools/AGENTS.md`). Dev: `cargo run -p deckino-tools`
  there. Release: `Deckino.Tools/scripts/publish-tools.ps1` packs it with Velopack and uploads it to the bucket's
  `toolbox/` prefix, where installed copies pick it up.
- Backups: Railway's scheduled backups of the "Deckino Db" volume, plus `bash scripts/test-db-restore.sh`, which
  dumps production over `railway ssh` into `data/backups/` and proves the dump restores (row counts per table).

## Training data

- Never advise spreading photo shoots over several days or sessions. The user takes photos when they have time,
  often many in one sitting, and that must not change how they're used: the extractor's dataset splits each photo
  on its own (near-duplicates of one frame stay together), never by capture day or session. Ask for the kinds of
  photos that are missing, not for when or how often to take them.

## SQL

- Always pass values to SQL as parameters, never by building strings. With EF use LINQ, or
  `SqlQuery`/`ExecuteSqlAsync` with an interpolated string (each `{value}` becomes a parameter); with Npgsql
  directly, use `NpgsqlParameter`. `ExecuteSqlRawAsync`/`SqlQueryRaw` only for SQL with no values in it.
- Only identifiers (table and column names) can't be parameters. Those must come from constants in the code,
  never from input.
- A parameter used in a `LIKE`/`ILIKE` pattern still treats `%` and `_` as wildcards. Escape them when the
  user's text should match literally.

## Testing

- Never write unit tests after you write code.
- Highly prefer E2E tests as the sole testing mechanism. Use them to verify complex
  features work. At the end of E2E tests, produce a verifiable and repeatable
  artifact (e.g. a report, screenshot, or exported file that can be re-generated
  and diffed).
- If you must test a system in isolation, first write down all the ways it could
  fail, then write the code.
