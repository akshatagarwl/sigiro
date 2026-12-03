---
"sigiro": minor
---

sigiro no longer uses PostgreSQL. `SIGIRO_CATALOG_URL` is removed: every project, self-hosted or hosted, keeps its own DuckLake file catalog (`catalog.ducklake`) and all admin state (instance status, alerts, ingest keys) lives in `admin.sqlite` in the data directory. Hosted mode is now selected by the Better Auth settings (`SIGIRO_AUTH_ISSUER`, `SIGIRO_AUTH_AUDIENCE`, `SIGIRO_AUTH_JWKS_URL`) and keeps tenants under `SIGIRO_HOSTED_DATA_DIR/tenants/`. `SIGIRO_S3_*` no longer needs a catalog URL, so a self-hosted install can keep its Parquet in S3 too. A hosted deployment that used a PostgreSQL catalog starts with empty tenant catalogs and must recreate its ingest keys.
