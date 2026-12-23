# Stowra

A configurable, multi-tenant warehouse management system in Rust and PostgreSQL. This is the core: no UI yet.

- `crates/domain`: types and rules (settings, location codes, stock movements), no I/O
- `crates/db`: PostgreSQL storage and migrations
- `crates/api`: REST API

## Run

Needs Rust and PostgreSQL 15 or newer. Create the local database user once:

```bash
sudo -u postgres psql -c "CREATE ROLE stowra LOGIN PASSWORD 'stowra' CREATEDB CREATEROLE" -c "CREATE DATABASE stowra OWNER stowra"
```

Start the API on `127.0.0.1:8080`; it creates its tables itself:

```bash
cargo run -p stowra-api
```

Run the tests; each database test gets its own temporary database:

```bash
cargo test
```

| Variable | Meaning |
|---|---|
| `DATABASE_URL` | PostgreSQL connection |
| `STOWRA_ADMIN_TOKEN` | token that may create organizations, at least 16 characters |
| `STOWRA_LISTEN` | listen address, default `127.0.0.1:8080` |

`.cargo/config.toml` sets the first two for local development only.

## API

Send `Authorization: Bearer <token>`: the admin token to create an organization, and the `api_key` from that answer for everything else.

| Request | Body |
|---|---|
| `GET /health` | |
| `POST /v1/organizations` | `name` |
| `POST /v1/warehouses` | `name`, `settings`? |
| `POST /v1/stock-owners` | `name`, `settings`? |
| `POST /v1/warehouses/{id}/locations` | `code` |
| `POST /v1/stock-owners/{id}/materials` | `code`, `name` |
| `POST /v1/warehouses/{id}/receipts` | `stock_owner_id`, `material_id`, `to_location_id`, `quantity`, `hu`?, `batch`?, `expiry`?, `id`? |
| `POST /v1/warehouses/{id}/moves` | the same plus `from_location_id` |
| `GET /v1/locations/{id}/stock` | |
| `GET /v1/materials/{id}/stock` | |

Send your own UUID as the `id` of a receipt or move, and it is safe to repeat the request after a lost connection.
Errors look like `{"code": "insufficient_stock", "message": "...", "requested": 11, "available": 10}`.

## How stock stays right

- `movement` is an append-only ledger. A database trigger keeps `stock` equal to its sum, and a constraint refuses negative stock.
- The API works as the restricted role `stowra_app`, which cannot edit the ledger or the stock.
- Row level security shows each transaction only its own organization's rows.
