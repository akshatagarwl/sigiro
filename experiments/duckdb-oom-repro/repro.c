/*
 * One DuckDB instance, one writer connection committing small transactions,
 * and reader connections running queries that exceed memory_limit.
 *
 * Observed with DuckDB v2.0.1: the writer's COMMIT fails with Out of Memory,
 * the rollback then also fails with Out of Memory, and the database is
 * invalidated ("FATAL Error: Failed: database has been invalidated"); in some
 * runs the process segfaults in UndoBufferPointer::Pin.
 *
 * usage: repro <dir> <ducklake|plain> [seconds] [readers]
 * build: cc -O1 -g repro.c -I<libduckdb> -L<libduckdb> -lduckdb -lpthread -o repro
 */
#include "duckdb.h"
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static duckdb_database db;
static atomic_int stop;
static atomic_long commits, commit_errors, reader_ok, reader_oom, reader_other;
static atomic_int invalidated;
static int ducklake;

static void connect(duckdb_connection *con) {
	duckdb_connect(db, con);
	if (ducklake) {
		duckdb_query(*con, "USE lake", NULL);
	}
}

static int run(duckdb_connection con, const char *sql, char *err, size_t errlen) {
	duckdb_result res;
	int failed = duckdb_query(con, sql, &res) == DuckDBError;
	if (failed && err) {
		snprintf(err, errlen, "%s", duckdb_result_error(&res));
	}
	duckdb_destroy_result(&res);
	return failed;
}

static void must(duckdb_connection con, const char *sql) {
	char err[2048];
	if (run(con, sql, err, sizeof err)) {
		fprintf(stderr, "setup failed: %s\n%s\n", sql, err);
		exit(2);
	}
}

static void note_error(const char *who, const char *err) {
	if (strstr(err, "invalidated") && !atomic_exchange(&invalidated, 1)) {
		printf("%s: database invalidated: %.600s\n", who, err);
	}
}

static void *writer(void *arg) {
	(void)arg;
	duckdb_connection con;
	connect(&con);
	char sql[512], err[4096];
	long first_error_printed = 0;
	for (long i = 0; !atomic_load(&stop); i++) {
		snprintf(sql, sizeof sql,
		         "BEGIN; INSERT INTO spans SELECT now(), 'w-%ld-' || range, repeat('a', 60) FROM range(3);"
		         " UPDATE stats SET n = n + 3, last = now(); COMMIT;",
		         i);
		if (run(con, sql, err, sizeof err)) {
			atomic_fetch_add(&commit_errors, 1);
			run(con, "ROLLBACK", NULL, 0);
			if (!first_error_printed++) {
				printf("writer: first commit error: %.400s\n", err);
			}
			note_error("writer", err);
		} else {
			atomic_fetch_add(&commits, 1);
		}
	}
	duckdb_disconnect(&con);
	return NULL;
}

static void *reader(void *arg) {
	long id = (long)arg;
	duckdb_connection con;
	connect(&con);
	const char *queries[] = {
	    "SELECT length(string_agg(repeat(span_id || attrs, 20), ',')) FROM spans",
	    "SELECT len(list(repeat(span_id || attrs, 20))) FROM spans",
	    "SELECT count(*) FROM (SELECT repeat(span_id || attrs, 20) s FROM spans ORDER BY s OFFSET 1)",
	    "SELECT count(*), sum(n) FROM spans, stats",
	};
	char err[4096];
	for (long i = id; !atomic_load(&stop); i++) {
		if (run(con, queries[i % 4], err, sizeof err)) {
			if (strstr(err, "Out of Memory")) {
				atomic_fetch_add(&reader_oom, 1);
			} else {
				atomic_fetch_add(&reader_other, 1);
			}
			note_error("reader", err);
		} else {
			atomic_fetch_add(&reader_ok, 1);
		}
	}
	duckdb_disconnect(&con);
	return NULL;
}

int main(int argc, char **argv) {
	if (argc < 3) {
		fprintf(stderr, "usage: %s <dir> <ducklake|plain> [seconds] [readers]\n", argv[0]);
		return 2;
	}
	setvbuf(stdout, NULL, _IOLBF, 0);
	const char *dir = argv[1];
	ducklake = strcmp(argv[2], "ducklake") == 0;
	int seconds = argc > 3 ? atoi(argv[3]) : 60;
	int readers = argc > 4 ? atoi(argv[4]) : 3;
	char path[1024], sql[2048];

	snprintf(path, sizeof path, "%s/plain.duckdb", dir);
	if (duckdb_open(ducklake ? NULL : path, &db) == DuckDBError) {
		fprintf(stderr, "open failed\n");
		return 2;
	}
	duckdb_connection con;
	duckdb_connect(db, &con);
	printf("duckdb %s, mode %s, %d readers, %ds\n", duckdb_library_version(), argv[2], readers, seconds);
	snprintf(sql, sizeof sql, "SET memory_limit = '512MB'; SET threads = 4; SET temp_directory = '%s/tmp';", dir);
	must(con, sql);
	if (ducklake) {
		must(con, "INSTALL ducklake; LOAD ducklake;");
		snprintf(sql, sizeof sql,
		         "ATTACH 'ducklake:%s/catalog.ducklake' AS lake (DATA_PATH '%s/data/'); USE lake;"
		         " CALL lake.set_option('data_inlining_row_limit', 1000);",
		         dir, dir);
		must(con, sql);
	}
	must(con, "CREATE TABLE spans (ts TIMESTAMPTZ, span_id VARCHAR, attrs VARCHAR);"
	          " INSERT INTO spans SELECT now(), 'seed-' || range, md5(range::VARCHAR) FROM range(400000);"
	          " CREATE TABLE stats (n BIGINT, last TIMESTAMPTZ); INSERT INTO stats VALUES (0, now());");

	pthread_t w, r[64];
	pthread_create(&w, NULL, writer, NULL);
	sleep(2);
	long base = atomic_load(&commits);
	for (long i = 0; i < readers && i < 64; i++) {
		pthread_create(&r[i], NULL, reader, (void *)i);
	}
	for (int s = 1; s <= seconds; s++) {
		sleep(1);
		if (s % 10 == 0) {
			printf("t=%ds commits=%ld commit_errors=%ld reader_ok=%ld reader_oom=%ld reader_other=%ld\n", s,
			       atomic_load(&commits) - base, atomic_load(&commit_errors), atomic_load(&reader_ok),
			       atomic_load(&reader_oom), atomic_load(&reader_other));
			fflush(stdout);
		}
	}
	atomic_store(&stop, 1);
	pthread_join(w, NULL);
	for (long i = 0; i < readers && i < 64; i++) {
		pthread_join(r[i], NULL);
	}
	char err[2048];
	int alive = !run(con, "SELECT count(*) FROM spans", err, sizeof err);
	printf("result: invalidated=%d database usable afterwards=%s\n", atomic_load(&invalidated),
	       alive ? "yes" : "no");
	duckdb_disconnect(&con);
	duckdb_close(&db);
	return atomic_load(&invalidated) ? 1 : 0;
}
