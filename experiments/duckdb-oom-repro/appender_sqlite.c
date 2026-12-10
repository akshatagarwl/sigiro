/*
 * Does the C appender (duckdb_appender_create_ext with a catalog, as sigiro's
 * appender_to_catalog_and_db does) work on a DuckLake table whose catalog is
 * SQLite, including inlined rows, and does a second instance see the rows?
 *
 * usage: appender_sqlite <dir>
 */
#include "duckdb.h"
#include <stdio.h>
#include <stdlib.h>

static void must(duckdb_connection con, const char *sql) {
	duckdb_result res;
	if (duckdb_query(con, sql, &res) == DuckDBError) {
		fprintf(stderr, "failed: %s\n%s\n", sql, duckdb_result_error(&res));
		exit(1);
	}
	duckdb_destroy_result(&res);
}

static long count(duckdb_connection con, const char *sql) {
	duckdb_result res;
	if (duckdb_query(con, sql, &res) == DuckDBError) {
		fprintf(stderr, "failed: %s\n%s\n", sql, duckdb_result_error(&res));
		exit(1);
	}
	long n = (long)duckdb_value_int64(&res, 0, 0);
	duckdb_destroy_result(&res);
	return n;
}

static void open_lake(const char *dir, duckdb_database *db, duckdb_connection *con) {
	char sql[1024];
	duckdb_open(NULL, db);
	duckdb_connect(*db, con);
	snprintf(sql, sizeof sql,
	         "INSTALL ducklake; INSTALL sqlite; LOAD ducklake; LOAD sqlite;"
	         " ATTACH 'ducklake:sqlite:%s/catalog.sqlite' AS lake (DATA_PATH '%s/data/');",
	         dir, dir);
	must(*con, sql);
}

int main(int argc, char **argv) {
	duckdb_database writer_db, reader_db;
	duckdb_connection writer, reader;
	open_lake(argv[1], &writer_db, &writer);
	must(writer, "CALL lake.set_option('data_inlining_row_limit', 1000);"
	             " CREATE TABLE lake.t (id BIGINT, s VARCHAR);");
	open_lake(argv[1], &reader_db, &reader);

	for (int round = 0; round < 2; round++) {
		int rows = round == 0 ? 10 : 5000; /* inlined, then a Parquet file */
		must(writer, "BEGIN");
		duckdb_appender app;
		if (duckdb_appender_create_ext(writer, "lake", "main", "t", &app) == DuckDBError) {
			fprintf(stderr, "appender create failed: %s\n", duckdb_appender_error(app));
			return 1;
		}
		for (int i = 0; i < rows; i++) {
			duckdb_append_int64(app, i);
			duckdb_append_varchar(app, "x");
			duckdb_appender_end_row(app);
		}
		if (duckdb_appender_close(app) == DuckDBError) {
			fprintf(stderr, "appender close failed: %s\n", duckdb_appender_error(app));
			return 1;
		}
		duckdb_appender_destroy(&app);
		must(writer, "COMMIT");
		printf("round %d: appended %d, writer sees %ld, other instance sees %ld, inlined tables %ld\n",
		       round, rows, count(writer, "SELECT count(*) FROM lake.t"),
		       count(reader, "SELECT count(*) FROM lake.t"),
		       count(writer, "SELECT count(*) FROM duckdb_tables() WHERE table_name LIKE 'ducklake_inlined%'"));
	}
	must(writer, "CHECKPOINT lake");
	printf("after CHECKPOINT: other instance sees %ld\n", count(reader, "SELECT count(*) FROM lake.t"));
	return 0;
}
