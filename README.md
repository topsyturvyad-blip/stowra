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
| `POST /v1/warehouses/{id}/moves` | the same plus `from_location_id`, `to_hu`? |
| `POST /v1/warehouses/{id}/pallet-moves` | `stock_owner_id`, `hu`, `to_location_id`, `id`? |
| `POST /v1/warehouses/{id}/corrections` | `stock_owner_id`, `material_id`, `location_id`, `change` (+/-), `reason`, `hu`?, `batch`?, `expiry`?, `id`? |
| `POST /v1/warehouses/{id}/orders` | `stock_owner_id`, `number`, `recipient`, `planned_date`, `lines`: [`material` (code), `quantity`, `batch`?] |
| `GET /v1/orders/{id}` | |
| `POST /v1/orders/{id}/release` | |
| `POST /v1/orders/{id}/picks` | `reservation_id`, `quantity`, `to_location_id`, `to_hu`?, `from`? {`location_id`, `hu`?, `batch`?, `expiry`?}, `id`? |
| `POST /v1/orders/{id}/not-here` | `reservation_id`, `id`? |
| `POST /v1/orders/{id}/serials` | `order_line_id`, `scanned_by` (`operator` or `admin`), `serials` |
| `DELETE /v1/orders/{id}/serials/{serial}` | |
| `POST /v1/orders/{id}/issue` | `{}` for everything picked, or `lines`: [`order_line_id`, `quantity`]; `id`? |
| `GET /v1/locations/{id}/stock` | |
| `GET /v1/materials/{id}/stock` | |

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
