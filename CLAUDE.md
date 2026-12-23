# Stowra

A new configurable, multi-tenant warehouse management system (WMS), written from scratch in Rust, to be sold worldwide.
First targets: 3PL warehouses with many stock owners, and warehouses of online shops.

Report to the owner (Ervin) in Bulgarian, plain words, short. Code, comments, commits and README are in English.

## Rules

- Multi-tenant from day one: organization -> warehouses -> locations + stock owners. Every row carries `organization_id`. One organization never sees another's data, and the database enforces it (Postgres row level security).
- Every difference between warehouses or stock owners is a SETTING, never an `if` on a customer name.
- Stock is an append-only ledger of movements. Current stock is derived from it and must always agree. Stock can never go negative.
- Reservations follow the stock when it is moved.
- Operators work on phones, often typing instead of scanning; weak signal is normal.
- No real customer data anywhere, invented demo data only.
- Small commits, never force-push.
- Every step ends with `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` green.

## Stack

Rust (axum, sqlx, tokio) + PostgreSQL, REST API + webhooks. Later: React + TypeScript web and an offline-first phone app. EU hosting, separate live and test.

## Stock owner settings

- pallets/HU: none, optional, required
- pallet number source: delivery, generated, manual
- serials: no, optional, required at issue
- who scans serials: operator, admin, both
- batches: no, yes, exact batch without substitution
- expiry: no, FEFO
- units: PC only or packs
- reserve at: order import or release
- pick strategy, an ordered list of: exact quantity first, lowest level, whole pallet, smallest pallet that covers
- partial issue; labels; wrapping; material code normalization

## Warehouse settings

- location code template (zone, aisle, column, level, position)
- level step (e.g. 00, 10, 20)
- places per level with exceptions; passages
- zones: receiving, shipping, wrapping, packing, returns
- lost-stock location
- location scanning: barcode or typing
- pallet sizes and the places they take
- shifts, breaks, time zone

## Processes (switchable steps)

- Inbound: advance notice, receiving (file, paste, manual), pallet labels, putaway.
- Outbound: order import, reservation, picking (per order or wave), distribution, serial scan, packing/courier label, issue in external system, wrapping, pallet labels, delivery note, loading.
- Internal: moves (also of reserved stock), lost stock (not here / found it), corrections with reason, stock count, returns, other logged work.
