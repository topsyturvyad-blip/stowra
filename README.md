# Stowra

A configurable, multi-tenant warehouse management system in Rust and PostgreSQL. This is the core: no UI yet.

- `crates/domain`: types and rules (settings, location codes, stock movements), no I/O
- `crates/db`: PostgreSQL storage and migrations
- `crates/api`: REST API

## Try it

With Docker, and any secret of at least 16 characters:

```bash
export STOWRA_ADMIN_TOKEN="$(openssl rand -hex 16)"
```

```bash
docker compose up --build --detach
```

Add two invented companies, a logistics company with pallets and serial numbers and an online shop without pallets. It prints how to log in to them:

```bash
docker compose exec api demo
```

## Run without Docker

Needs Rust and PostgreSQL 15 or newer. Create the local database user once:

```bash
sudo -u postgres psql -c "CREATE ROLE stowra LOGIN PASSWORD 'stowra' CREATEDB CREATEROLE" -c "CREATE DATABASE stowra OWNER stowra"
```

Start the API on `127.0.0.1:8080`; it creates its tables itself:

```bash
cargo run -p stowra-api
```

Add the demo companies to it:

```bash
cargo run -p stowra-api --bin demo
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
| `STOWRA_PRIVATE_WEBHOOKS` | `1` lets webhooks go to private addresses; never on a live server |

`.cargo/config.toml` sets the first two for local development only.

## API

Send `Authorization: Bearer <token>`: the admin token to create an organization; for everything else the `api_key` from that answer, or the token of a user who logged in.

`GET /openapi.json` describes every request, made from the code itself. Open it in any OpenAPI viewer. In short:

| Part | Paths |
|---|---|
| Logging in, users, API keys | `/v1/login`, `/v1/me`, `/v1/users`, `/v1/api-keys` |
| Warehouses, places, stock owners, materials | `/v1/warehouses`, `/v1/stock-owners`, `/v1/materials` |
| Stock | `/v1/warehouses/{id}/receipts`, `moves`, `pallet-moves`, `corrections`, `movements`; `/v1/locations/{id}/stock` |
| Receiving | `/v1/warehouses/{id}/deliveries`, `/v1/deliveries/{id}`, `/v1/warehouses/{id}/putaway` |
| Orders | `/v1/warehouses/{id}/orders`, `/v1/orders/{id}` with `picks`, `not-here`, `serials`, `steps`, `labels`, `delivery-note`, `issue` |
| Waves | `/v1/warehouses/{id}/waves`, `/v1/waves/{id}` |
| Stock counts | `/v1/warehouses/{id}/counts`, `/v1/counts/{id}` |
| Measuring work | `/v1/warehouses/{id}/performance`, `work-log` |
| Audit log, webhooks | `/v1/audit`, `/v1/webhooks` |

| Role | Permissions |
|---|---|
| owner | all: `read`, `work`, `import`, `manage`, `audit`, `users` |
| admin | all but `users` |
| operator | `read`, `work` |
| auditor | `read`, `audit` |

An API key has the permissions it was given.

Send your own UUID as `id` where there is one, and it is safe to repeat the request after a lost connection.
Errors look like `{"code": "insufficient_stock", "message": "...", "requested": 11, "available": 10}`.

## How an order goes out

1. **Import** saves the order; a number the owner already used is skipped (`200` with the existing order instead of `201`). With `reserve_at: order_import` the goods are reserved at once, otherwise on **release**. If anything is short, nothing is reserved and the answer lists every short line.
2. The owner's `pick_strategy` chooses the goods: each rule, in order, narrows the choice, and one that fits nothing is skipped. With FEFO the earliest expiry comes first, expired goods are never reserved, and lost stock is the last resort.
3. **Pick** puts the goods down on the location you name. `from` says that the operator took other, unpromised goods.
4. **Not here** sends all stock the system still expects there to the lost-stock location, and every reservation on it looks elsewhere.
5. **Issue** closes the order. Picked goods that are not issued return to where they came from; issuing less than ordered needs `partial_issue`.

A pallet is in one place only. Goods taken off it become loose, or get a new numbered pallet when the owner's `pallets` is `required`.

## How stock stays right

- `movement` is an append-only ledger. A database trigger keeps `stock` equal to its sum, and a constraint refuses negative stock.
- The API works as the restricted role `stowra_app`, which cannot edit the ledger or the stock.
- Row level security shows each transaction only its own organization's rows.
