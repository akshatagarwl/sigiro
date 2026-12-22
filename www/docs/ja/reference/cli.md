---
title: CLI
description: sigiro のすべてのサブコマンド、その引数、読み取る環境変数（ホスト型のサインアップとログインを含む）。
sidebar:
  order: 2
---

`sigiro` には 8 つのサブコマンドがあります。クライアントコマンドは成功時にインデント付きの JSON を
出力します。サーバーコマンドはそのプロトコルまたはリスナーに接続されたまま動作し続けます。

ホスト型の新しいアカウントを作るには、`sigiro signup --name "Your Name" --email
you@example.com` を実行します。6 桁の OTP をメールで送り、ターミナルで安全に入力を求め、
個人ワークスペースをちょうど 1 つ作成して有効化し、OAuth デバイス認証を内部で完了して、
リフレッシュ／アクセス認証情報を OS の認証情報ストアに保存します。既存のアカウントでは、
ブラウザーを使う `sigiro auth login` を使ってください。`--no-browser` を付けると、代わりに
確認用 URL を表示します。`sigiro auth status`、`sigiro auth token`、`sigiro auth logout` で
保存済みのセッションを管理します。

グローバルフラグ `--token <TOKEN>` は、自動化のための明示的な上書きです。
`SIGIRO_ACCESS_TOKEN` より優先されます。オープンモードのセルフホストサーバーでは不要ですが、
OAuth/JWT トークンを検証するサーバーでは必要です。

すべてのクライアントサブコマンド（`status`、`mcp`）は、次の順序で接続先サーバーを選びます。

1. `SIGIRO_ENDPOINT` が設定されていればそれ。
2. `sigiro auth login` または `sigiro signup` がセッションを保存していれば
   `https://sigiro.com`。
3. それ以外は `http://localhost:9999`。

そのため、ホスト型 sigiro にサインインした後は、ローカルで `sigiro serve` が動いていても、
これらのコマンドは `sigiro.com` と通信します。ローカルサーバーに接続するには
`SIGIRO_ENDPOINT=http://localhost:9999` を設定するか、`sigiro auth logout` を実行してください。

## ホスト型エージェント認証

sigiro は内部で公式の Agent Auth 実装を使っており、オンボーディング用の 2 つ目の CLI は
提供していません。委任ホストの登録、1 回限りの承認、最小権限の capability 付与、トークンの使用、
鍵のローテーション、失効については
[Agent Auth でエージェントをオンボーディングする](/docs/how-to/agent-auth) を参照してください。

## ingest-keys

ホスト型 sigiro で長時間動作するサービス向けの固定キーで、15 分で失効する `sigiro auth token` の代わりに使います。キーはログインが紐づくワークスペースに属し、`Authorization: Bearer <key>` として送信され、テレメトリの送信だけができます。

| コマンド                                  | 動作                                                         |
| ----------------------------------------- | ------------------------------------------------------------ |
| `sigiro ingest-keys create --name <NAME>` | キーを作成して一度だけ表示します。保持するのはハッシュだけです |
| `sigiro ingest-keys list`                 | ID、名前、最終使用、取り消し状態を一覧表示します。秘密は出しません |
| `sigiro ingest-keys revoke <ID>`          | キーを取り消します。以後、その送信元は `401` を受け取ります    |

キーを管理できるのはご自身のログインだけです。Agent Auth トークンやインジェストキーでは管理できません。

## serve

OTLP gRPC サーバー、OTLP HTTP サーバー、クエリ API を起動します。

| フラグ                    | 上書きする変数          | 既定値                  |
| ------------------------- | ----------------------- | ----------------------- |
| `--data-dir <PATH>`       | `SIGIRO_DATA_DIR`       | `~/.local/share/sigiro` |
| `--http-port <PORT>`      | `SIGIRO_HTTP_PORT`      | `9999`                  |
| `--otlp-http-port <PORT>` | `SIGIRO_OTLP_HTTP_PORT` | `4318`                  |
| `--otlp-grpc-port <PORT>` | `SIGIRO_GRPC_PORT`      | `4317`                  |

サーバーに必要なものはすべてバイナリに組み込まれています。起動時に何もダウンロードせず、
オフラインでも動作します。

認証なしのサーバー (セルフホストの既定) は、Web ダッシュボードも
`http://localhost:9999/dashboard/` で提供します。ダッシュボードはバイナリに組み込まれて
います。別の静的ビルドを使うには、そのビルドを含むディレクトリ (`dashboard/dist`) を
`SIGIRO_DASHBOARD_DIR` に設定します。

### ストレージと取り込み

`200` (OTLP/HTTP) または `OK` (OTLP/gRPC) は、リクエストの行がプロジェクトの
DuckLake カタログにコミットされ、再起動後も残ることを意味します。コミットできない
リクエストには `503` と `Retry-After: 1` (gRPC では `UNAVAILABLE`) が返ります。
その内容は何も保存されていないため、再送しても二重に保存されません。`507` を返すのは
ディスク上限だけです。

小さなコミットは、1 件ごとに Parquet ファイルを作るのではなくカタログファイルに保存
されます。各プロジェクトのライターは、取り込み中は 1 時間ごとに、アイドルになったとき
に 1 回、DuckLake の `CHECKPOINT` を実行します。チェックポイントは保存された行を
Parquet に書き出し、小さなファイルをまとめます。失敗したチェックポイントは 30 秒後に、
その後は間隔を広げて再試行され、取り込みを止めることはありません。`GET /health` は
`storage` の下に、各プロジェクトの最後のチェックポイント、最後の成功以降の失敗回数、
データファイル数、チェックポイント待ちの行数を表示します。

次の設定は環境変数だけで指定でき、起動時に一度だけ読み込まれます。

| 変数                                | 既定値                     | 意味                                                                    |
| ----------------------------------- | -------------------------- | ----------------------------------------------------------------------- |
| `SIGIRO_RETENTION_DAYS`             | `7`                        | テレメトリを保持する日数。`0` ですべて保持                              |
| `SIGIRO_MAX_DISK_BYTES`             | `0` (無効)                 | データディレクトリがこのバイト数を超えると取り込みに `507` を返す       |
| `SIGIRO_CHECKPOINT_INTERVAL_SECS`   | `3600`                     | 取り込み中のプロジェクトのチェックポイント間隔 (秒)                     |
| `SIGIRO_INGEST_QUEUE_BYTES`         | `134217728` (128 MiB)      | 全プロジェクトでコミット待ちにできるデコード済みバイト数。超えると 503  |
| `SIGIRO_INGEST_PROJECT_QUEUE_BYTES` | `33554432` (32 MiB)        | そのうち 1 プロジェクトが使える量                                       |
| `SIGIRO_DUCKDB_MEMORY_LIMIT`        | `400MB`                    | 開いているプロジェクト 1 つのクエリ用 DuckDB メモリ                     |
| `SIGIRO_DUCKDB_INGEST_MEMORY_LIMIT` | `256MB`                    | 開いているプロジェクト 1 つの取り込み用 DuckDB メモリ。クエリとは別     |
| `SIGIRO_DUCKDB_TOTAL_MEMORY_LIMIT`  | マシンのメモリの半分       | 開いている全プロジェクトの DuckDB メモリ。同時に開ける数を決める        |
| `SIGIRO_DUCKDB_THREADS`             | CPU 数                     | プロジェクトごとのクエリ用 DuckDB スレッド数。取り込みは最大 2          |
| `SIGIRO_MAX_INGEST_BODY_BYTES`      | `8388608` (8 MiB)          | 展開後のリクエスト本文の上限                                            |
| `SIGIRO_SHUTDOWN_TIMEOUT_SECS`      | `5`                        | シャットダウン時に全ライターが停止するまでの単一の期限                  |

データディレクトリにはストレージ形式のバージョンが記録されます。1.0 までは、sigiro は
保存済みのテレメトリを移行しません。新しい形式のリリースは古いディレクトリでは起動せず、
どのディレクトリかを示します。バックアップは、sigiro を停止した状態でデータディレクトリ
全体をコピーします。リセットするには、sigiro を停止し、ディレクトリを別の場所に移して
から sigiro を再び起動します。

## query

`sigiro query "<SQL>"` はローカルクライアントではなく、**フェデレーション型のコーディネーター**です。
1 つ以上のエッジを解決し、各エッジに部分クエリを送り、部分結果を 1 つの答えにまとめます。

| フラグ                    | 型         | 既定値 |
| ------------------------- | ---------- | ------ |
| `<SQL>`                   | 文字列     | なし   |
| `--edge <NAME=HOST:PORT>` | 繰り返し可 | なし   |
| `--full-scan`             | フラグ     | オフ   |

エッジは `SIGIRO_EDGES`（カンマ区切りの `name=host:port`）とすべての `--edge` をそのまま使います。
探索は行いません。エッジが 0 個の場合、何もない相手に対して実行するのではなく、コマンドは失敗します。

したがって `sigiro query` は、ホスト型の `sigiro.com` や通常のローカルサーバーに対しては
**動作しません**。エッジは `SIGIRO_QUERY_SURFACE=quack` でデータを提供する必要があり、
`--edge` または `SIGIRO_EDGES` で指定する必要があります。ホスト型 sigiro や 1 台のローカル
サーバーに対して SQL を実行するには、[MCP エンドポイント](#mcp)の `run_query` ツールを使うか、
SQL を `/v1/query` に POST してください。

```bash
curl -s https://sigiro.com/v1/query \
  -H "Authorization: Bearer $(sigiro auth token)" \
  --data "SELECT service_name, count(*) AS spans FROM sigiro_spans
          WHERE timestamp > now() - INTERVAL '1 hour' GROUP BY 1"
```

`--full-scan` を指定すると、`timestamp` に対する `WHERE` の範囲指定がないクエリを許可します。
既定では、sigiro はそのようなクエリを拒否します。

## status

`sigiro status` は、上記の方法で選ばれたサーバーの `/health` エンドポイントを読み取り、
ヘルスブロックと、直近 5 分間のスパン数とログ数を含む `recent_ingest` ブロックを出力します。
`endpoint` フィールドは、確認したサーバーを示します。`/health` には鍵は不要です。

## healthcheck

`sigiro healthcheck` はローカルの `/health` エンドポイントを確認し、サーバーの準備ができている
ときだけ `0` で終了します。distroless イメージにはシェルも `curl` もないため、これがコンテナの
`HEALTHCHECK` になります。

## mcp

stdio アダプターの `sigiro mcp` は削除されました。現在は接続先を表示するだけです。`sigiro serve` が HTTP ポートの
`/mcp` で、streamable HTTP により Model Context Protocol を自ら提供します。`list_services`、`describe_service`、
`run_query`、`search_agent_logs` と、ドキュメントツール（`search_docs`、`get_page`、`list_pages`、
`get_navigation`）を公開するため、分析エージェントは HTTP リクエストを自分で組み立てずに sigiro を調べられます。
ツールは応答するサーバーの中で動くので、常に実行中のバージョンと一致し、エージェントのセッションごとにプロセスを
起動することもありません。

エージェントに HTTP サーバーとして登録します。

```bash
claude mcp add --transport http sigiro http://localhost:9999/mcp   # Claude Code
codex mcp add sigiro --url http://localhost:9999/mcp                # Codex
pi mcp add sigiro --url http://localhost:9999/mcp                   # Pi
```

`SIGIRO_HTTP_PORT` を変更した場合は、そのサーバーのポートを使ってください。認証のないサーバーは、`Host` がループバック
（`localhost`、`127.0.0.1`、`::1`）の MCP リクエストだけを受け付けるため、Web ページが DNS リバインディングで
アクセスすることはできません。認証を有効にすると、ツールごとに OAuth スコープが必要です。`list_services` と
`describe_service` には `services:read`、`run_query` と `search_agent_logs` には `query:read` が必要です。
リクエストはステートレスな JSON なので、サーバーを再起動してもクライアントはそのまま動き続けます。

`run_query` では、`timestamp > now() - INTERVAL '1 hour'` のようにタイムスタンプ値で `timestamp` を絞り込んで
ください。結果の行ではタイムスタンプと `duration` が Unix エポックからのマイクロ秒で表示されますが、`timestamp` を
整数と比較すると失敗します。

ドキュメントツールはバイナリに組み込まれたドキュメントのコピーから答えるので、実行中のリリースの内容を説明します。
最新のドキュメントは、サインインなしで `https://sigiro.com/mcp/docs` にあります。

ホスト版 sigiro は、ブラウザで OAuth サインインするエージェント向けに `https://sigiro.com/mcp` で MCP を提供します。
