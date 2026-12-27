# mbs4

mbs4 is a Rust application for managing an ebook library.

mbs4 = My BookShelf 4

It's successor of [mybookshelf2](https://github.com/izderadicka/mybookshelf2). 

Historically I wanted application that can have multiple files of same type per ebook - which was limitation of Calibre - and with simple web based access so that was functional motivation.

But key motivation was to to play with technologies (mbs1 was python+Django, mbs2 was python+flask+asyncio+postgres, mbs3 was Java+Quarkus (microservice architecture, just PoC) and mbs4 is Rust), so some parts of solution might be bit overkill, others underdeveloped.

Why Rust -  maybe it's not best language for this type of application, but I do like Rust - and wanted to improve on idiomatic code and try Axum - so it's about using Rust in known "domain", which I have tried already in different stacks.

Web client (Typescript/Svelte5 SPA) [mbs4-client](https://github.com/izderadicka/mbs4-client/) - nothing special as I'm not so much on front-end side.

## Features

- local (username+password) or OIDC authentication
- user's cookie or bearer-token based API access
- very simple authorization based on roles (normal user (default), trusted user(Trusted), admin(Admin))
- ebook records with authors, genres, languages, series, and files
- users' bookshelf collections
- file uploads and downloads
- metadata extraction from uploaded ebook files
- ebook format conversion
- search
- server-sent events for background operations
- optional OpenAPI / Swagger UI
- optional MCP endpoint, so AI agents can search the library and read ebooks


## Tech stack

- Rust workspace
- Axum for the HTTP server
- SQLx with SQLite
- Tokio async runtime
- Utoipa + Swagger UI for API docs
- Calibre command-line tools for ebook metadata extraction and conversion
- LibreOffice-based preprocessing for some document conversions

## Run with Docker

The easiest way to run mbs4 is with Docker.

Start from [docker-compose-template.yml](/home/ivan/workspace/mbs4/docker-compose-template.yml:1), adjust the paths and host name for your environment, and run it with Docker Compose.

The compose template is set up to:

- store persistent data in a mounted `/data` directory
- optionally serve a built frontend from `/client`
- expose the application on port `4000`

After startup, open:

```text
http://localhost:4000/health
http://localhost:4000/swagger-ui
```

## CLI

Right now, the CLI is the only way to create users.

Create the first admin user with:

```bash
cargo run -p mbs4-cli -- create-user \
  --data-dir ./data \
  --name "Admin" \
  --email admin@localhost \
  --password password
```

You can use `--help` on the server and CLI commands for the rest.

## AI agents (MCP)

AI agents can use the library through an [MCP](https://modelcontextprotocol.io) endpoint at `/mcp`. An agent can check whether you have a given book, read it page by page, find passages in it, or download it, and then discuss it with you. All tools are read-only.

### Connect an agent

1. Set the public address of the server with `--base-url` (or `MBS4_BASE_URL`), e.g. `https://your.host.name`. Download links start with it, and the default `http://localhost:3000` works only on the same computer. If the server has a different address than the web client, set also `--base-backend-url`.

2. Create a token. It is valid only for MCP and is not tied to any user:

   ```bash
   cargo run -p mbs4-cli -- create-mcp-token --data-dir ./data --name notebook --validity "1 year"
   ```

   or in Docker:

   ```bash
   docker exec mbs4 mbs4-cli create-mcp-token --data-dir /data --name notebook
   ```

   If the command says that it is creating a new MCP secret, restart the server.

3. Add the server to your agent, e.g. to Claude Code:

   ```bash
   claude mcp add --transport http mbs4 https://your.host.name/mcp --header "Authorization: Bearer mbs4_mcp_..."
   ```

Anybody with the token can read the whole library, so use https. A single token cannot be revoked. To revoke all of them, delete the file `mcp-secret` in the data directory and restart the server. User logins are not affected.

Download links are valid for 15 minutes and work without the token.

### Limit access by IP address

`--mcp-allowed-ips` (or `MBS4_MCP_ALLOWED_IPS`) limits MCP and its download links to given addresses or ranges, e.g. `192.168.1.0/24,2001:db8::/32`. Without it there is no limit.

Behind a reverse proxy, all connections come from the proxy, so the server has to be told to trust its `X-Forwarded-For` header. Set `--mcp-trusted-proxies` (or `MBS4_MCP_TRUSTED_PROXIES`) to the address or range of the proxy. The client address is then the last one in the header. By default no proxy is trusted and the header is ignored. Only one proxy in front of the server is supported.

With the compose template:

1. Find the range of the network shared with nginx-proxy:

   ```bash
   docker network inspect proxy --format '{{(index .IPAM.Config 0).Subnet}}'
   ```

2. Set it in the compose file, together with the allowed clients:

   ```yaml
   environment:
     - MBS4_MCP_ALLOWED_IPS=192.168.1.0/24
     - MBS4_MCP_TRUSTED_PROXIES=172.18.0.0/16
   ```

3. Remove `ports` from the compose file. A client using the published port 4000 can appear to come from the same network, so it could forge the header.

All containers in that network are trusted too. If you do not want that, give nginx-proxy a fixed address and trust only that address.

### Build without MCP

MCP is the Cargo feature `mcp`, which is on by default. To leave it out, list only the other default features:

```bash
cargo build -p mbs4-server --no-default-features --features openapi,observability
cargo build -p mbs4-cli --no-default-features
```

## Run locally

If you do not want to use Docker, you can run the server directly with Cargo.

For metadata extraction and ebook conversion, mbs4 expects Calibre command-line tools to be installed. Some document conversions (.doc) also rely on LibreOffice.

## Workspace layout

The project is split into focused crates:

- `mbs4-server`: Axum server binary and runtime wiring
- `mbs4-app`: application logic and HTTP route handlers
- `mbs4-dal`: database access layer
- `mbs4-types`: shared types and config structures
- `mbs4-auth`: token and OIDC authentication support
- `mbs4-search`: search/indexing logic
- `mbs4-store`: file storage and download handling
- `mbs4-image`: image processing helpers
- `mbs4-calibre`: integration with Calibre and document conversion tools
- `mbs4-cli`: command-line utility for admin/import tasks
- `mbs4-e2e-tests`: end-to-end integration tests
- `mbs4-macros`: internal proc macros for DAL - repository pattern

## License

MIT or Apache-2.0 - you choose
