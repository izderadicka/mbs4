# MCP endpoint: design and plan

Status: in progress on the `feature/mcp` branch. See [Development process](#development-process) for what is done.

## Context

An AI agent should be able to check whether the mbs4 collection contains given ebooks, look at a book's details, then read the book and discuss it with its user. The server has search, ebook detail and Calibre conversion, but nothing an MCP client can use, and no way to get plain text of a book.

Main decisions:
- **Auth:** a dedicated, long-lived, prefixed MCP token, valid only for MCP and not tied to a user. No OAuth.
- **Text access:** the agent chooses between paged reading, finding a phrase in the book, or downloading the whole file through a signed URL.
- **Cache:** extracted text is kept in a hidden folder in the file store, not as a `conversion` row.
- **Optional:** MCP is a Cargo feature, so mbs4 can be compiled without it.
- **Process:** long-running feature branch, small PRs into it, each with all tests passing and a Codex review.

## Behaviour

Endpoint: `POST /mcp` (Streamable HTTP, stateless, JSON responses). All tools are annotated read-only.

| Tool | Input | Returns |
|---|---|---|
| `search_ebooks` | `query`, `limit` (default 10, max 50) | id, title, authors, series + index, language |
| `get_ebook` | `ebook_id` | description, authors, series, genres, language, rating, sources (id, format, size, quality), `text_available` |
| `read_ebook_text` | `ebook_id`, `offset` = 0, `length` = 20 000 (max 50 000) | text slice, `total_chars`, `next_offset`; heading outline with offsets when `offset` is 0 |
| `find_in_ebook` | `ebook_id`, `phrase`, `limit` (default 10, max 50) | passages with surrounding context and offsets, total match count |
| `get_ebook_download_link` | `ebook_id`, `kind` = `text` (default) or `original`, `source_id` (only for `original`, default is the best file) | signed URL valid 15 minutes, file name, size; usable with plain `curl` |

- Offsets count Unicode characters, not bytes. Page ends prefer a paragraph break.
- The outline has at most 200 headings; if there are more, the deepest levels are left out.
- Phrase search ignores case, Markdown emphasis and escapes, soft hyphens, and kinds of quotes, dashes and whitespace. Extracted texts are full of them, and an agent types plain characters. Accents matter.
- Books with only DjVu sources (3,849 in the test database) return a clear "no text available" error. `original` still works for them.
- If extraction takes over 45 s, the tool answers "still being prepared, try again shortly" while the work continues in the background.
- Search advice goes into the server instructions and tool description: every word must match; `*` after a word matches its beginning (`nadac* asimov`), which suits inflected Czech words; prefer title words plus author surname; omit years; retry with the original or translated title.

## Security

**MCP token**
- Format `mbs4_mcp_<jwt>`, signed with its own secret in `data-dir/mcp-secret`, separate from the login secret.
- `/mcp` accepts only this token, only from the `Authorization` header, never from a cookie. The REST API rejects it because the key and format differ, and `/mcp` rejects login tokens.
- Contents: a label (for logs), issue time and expiry. No user and no roles.
- To revoke, delete `mcp-secret` and restart. That invalidates all MCP tokens and download links but no logins. Single tokens cannot be revoked.

**Signed URLs**
- `GET /mcp-download/{token}`: signed with the second half of `mcp-secret`, so an MCP token cannot act as a link or the reverse. Carries source id and version, kind and expiry. An invalid or expired link gets 403. The version grows with every change of the source, so a link to a changed or deleted source gets 404.
- The URL starts with `--base-backend-url` (or `--base-url`), which therefore has to be the public address.

**Client IP limits (new server options)**
- The server runs behind nginx, so the client address comes from `X-Forwarded-For`. nginx appends the address it really saw, so the **right-most** entry is used; entries to its left come from the client and can be forged.
- `--mcp-allowed-ips` / `MBS4_MCP_ALLOWED_IPS`: comma-separated addresses or CIDR ranges. Empty means no restriction. Applies to `/mcp` and to download links; others get 403.
- `--mcp-trusted-proxies` / `MBS4_MCP_TRUSTED_PROXIES`: the header is used only when the connection comes from one of these. Default is none, so the header cannot be forged unless a proxy is configured. The README describes the setup with Docker. Any other connection is judged by its own address. If the right-most entry from a trusted proxy is not an address, the request is refused.
- Assumes one proxy in front, as in `docker-compose-template.yml`.
- The existing `client_ip` in `auth/mod.rs` is not reused, because it takes the left-most entry.

**`Host` check**
- rmcp by default accepts only requests addressed to `localhost`, so calls to the public host name would be refused. The check protects servers without authentication from malicious web pages (DNS rebinding). Every request here needs a header token, so the check is turned off.

**`Origin` check**
- The MCP specification asks servers to check `Origin`, also because of DNS rebinding. It is left out for the same reason: `/mcp` ignores cookies, so a web page cannot make an authenticated request without knowing the token.

## Changes

**1. Tokens (`crates/mbs4-auth`)**
- New `mcp.rs`: `McpTokenManager` with issue/validate for access tokens and download links, built on the JWT code in `token.rs`.
- New `secret.rs`: `load_or_create_secret(path)`, moved from `crates/mbs4-server/src/run.rs`, because the CLI may run before the server has created `mcp-secret`. The file is created atomically, so the server and the CLI cannot end up with different secrets.

**2. CLI: new `crates/mbs4-cli/src/commands/create_mcp_token.rs`**
- `create-mcp-token --data-dir … --name notebook --validity "1 year"`. Needs only the data directory, no database or user. Prints only the token to stdout. If it has to create `mcp-secret`, it says on stderr to restart a running server.

**3. Search (`crates/mbs4-search/src/sql.rs`, `normalize_query`)**
- Keep `*` directly after a word (`tit*`) and drop it anywhere else. `*` alone, `* asimov` and `nada**` are otherwise FTS5 errors. This applies to the web search too.
- MCP only: lowercase the query and drop `+`, because upper-case `AND`/`OR`/`NOT` are FTS5 operators and `crime AND` is an error. Web search keeps its operators.

**4. Text extraction**
- `mbs4-store/src/lib.rs`: add `StorePrefix::Texts` (`texts/`). Cache file is `{source_id}.md`; source ids are `AUTOINCREMENT`, so never reused.
- `mbs4-calibre/src/lib.rs`: add `Calibre::convert_to_text`, sharing the `.doc` pre-conversion with `convert`, passing `--txt-output-formatting=markdown --max-line-length=0`. Existing TXT conversions stay unchanged.
- `mbs4-app/src/ebook_format/convertor.rs`: add `Convertor::convert_to_text`, awaited directly rather than queued. It uses `CONVERSION_LIMITS` and the `ConversionObserver` (operation `text_extract`).
- New `mbs4-app/src/ebook_format/text.rs`, `TextExtractor`, available as `AppState::texts()`:
  - Chooses the source with the existing `pick_best_source`.
  - Runs each extraction in its own task, so a dropped request does not lose the work. Parallel calls for the same source wait for the same task and get its result, including a failure, so retries do not queue up more conversions.
  - `with_text` gives the cached text to a function in a blocking thread. At most 4 texts are loaded at a time, to limit memory.
  - `.txt` sources skip Calibre: UTF-8 if valid, otherwise windows-1250 (`encoding_rs`). Calibre's current path always assumes windows-1250, which garbles UTF-8 files.
- Delete the cached text, best effort, wherever a source is changed or deleted: REST source update and delete, ebook delete, CLI `cleanup`. The database is changed first, then the text is deleted. An extraction writes its text first, then checks that the source is unchanged. So whichever comes last removes a stale text, without locks. This stays compiled without the feature, so old files are still cleaned up.

**5. MCP module: new `crates/mbs4-app/src/mcp/`**
- `mod.rs` (service and router), `tools.rs` (handlers and DTOs), `reading.rs` (pure functions over the text: slicing by characters, Markdown heading outline, phrase search, which goes through the text once and keeps only the last characters), `auth.rs` (token layer and IP limits), `download.rs` (signed links, served by the existing `store::download::download_file` as an attachment).
- `rmcp` 3.17 with `server`, `macros`, `transport-streamable-http-server`; `with_legacy_session_mode(false)`, `with_json_response(true)`, `NeverSessionManager`, cancellation from `state.shutdown_signal()`.
- Search uses `state.search()`, then `EbookRepository::get` for language, skipping stale index entries.
- Tools return `ToolError` (`error.rs`), which the agent gets as a short message without internal details; the details are logged.

**6. Feature and wiring**
- Cargo feature `mcp` in `mbs4-app`, `mbs4-server` and `mbs4-cli`, with `rmcp`, `ipnet` and `encoding_rs` optional. On by default in server and CLI, like `openapi` and `observability`. It gates the routes, options, CLI command and text extraction.
- `crates/mbs4-server/src/run.rs`: mount both routes outside `TokenLayer`. The root paths are set here, `mbs4-app` defines only paths relative to them and gets the root path of downloads as a parameter, because it is part of the links. Return 404 for OAuth discovery paths (`/.well-known/oauth-*`, `/.well-known/openid-configuration`), also in a build without `mcp`, and for `/mcp/.well-known/*`: with `--static-dir`, the SPA fallback answers these with `index.html` and status 200, which can confuse MCP clients probing for OAuth.
- `.github/workflows/rust.yml`: add a check of server and CLI built without `mcp`.
- `README.md`: MCP section with building without it, token creation, IP limits behind nginx-proxy, and `claude mcp add --transport http mbs4 https://host/mcp --header "Authorization: Bearer mbs4_mcp_…"`.

## Development process

`feature/mcp` is the long-running branch for this work. Each step is a branch from it with a PR back into it. CI runs on every PR, whatever its target. PRs update this document when the design changes and mark their row below as done.

| PR | Content | Done |
|---|---|---|
| 1 | This document; search: correct handling of `*` | yes |
| 2 | Text extraction and cache, plus the `mcp` feature flag and CI check | yes |
| 3 | MCP tokens, `mcp-secret`, `create-mcp-token` | yes |
| 4 | `/mcp` endpoint with token layer, IP limits, `search_ebooks`, `get_ebook` | yes |
| 5 | `read_ebook_text`, `find_in_ebook` | yes |
| 6 | Signed download links, README | yes |
| 7 | Fixes from the review in issue #30 | yes |

For each PR:
1. Tests are written with the change. Formatting, clippy and the full workspace tests pass locally, with and without `mcp`.
2. Open the PR into `feature/mcp`; CI must be green.
3. Wait for the Codex review on GitHub. Fix valid findings, reply to disputed ones, and wait again for CI and review after pushing fixes.
4. The maintainer merges once CI is green and the review is resolved. The next PR starts from the updated `feature/mcp`.

After PR 7, a final PR takes `feature/mcp` into `master`, with the same checks. `master` is merged into the feature branch whenever it moves.

## Known limits

- A cloud-hosted client such as claude.ai needs the server reachable over public HTTPS, and connects from its provider's addresses rather than the user's computer, so IP limits would block it.
- The compose template also publishes port 4000 directly. A connection there can bypass nginx and, seen through Docker's gateway address, forge the header. When using IP limits, remove that port mapping, as the README says. A valid token is still required either way.

## Verification

1. **Unit tests:** token prefix, expiry and key separation; IP matching through a trusted proxy, with a forged left-most `X-Forwarded-For` entry, and with the header sent by an untrusted peer; `*` handling; character slicing with Czech text; outline; phrase search; TXT decoding.
2. **E2E:** new `crates/mbs4-e2e-tests/tests/server-tests/mcp.rs`, using `prepare_env`, `launch_env` and the upload helper from `batch_convert.rs` (moved to `src/rest.rs`). Posts JSON-RPC with `reqwest` and covers:
   - `/mcp` refuses a missing token, a login token and a login cookie; REST refuses an MCP token
   - a client outside the allowed range gets 403 on `/mcp` and on a download link
   - `initialize`, `tools/list`; upload `Holmes.epub`, search (also with `holm*`), detail, paging without gaps, and find
   - the download link works without auth; tampered links and MCP tokens used as links are refused
   - no `conversion` row is created, and the cached file disappears when the ebook is deleted
   - an unknown id and a book without convertible sources give clear errors
3. **Checks per PR:** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features`, `cargo test --workspace`, and `cargo check` of server and CLI without `mcp`. Build once, then run independent test packages side by side.
4. **By hand, before the final PR:** run the server on `test-data`, create a token, connect Claude Code from another computer, ask whether the collection has a given book and discuss a chapter. Also time one PDF and one DOC source.
