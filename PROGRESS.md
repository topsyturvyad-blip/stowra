# Progress

What is done, which decisions were made and why, and what is left. The newest step is last.

## Step 1: core

Organizations, warehouses, stock owners, locations, materials, append-only ledger, REST API with a key per organization.

- Stock owners belong to the organization, not to one warehouse, so an owner can keep goods in several warehouses.
- Current stock is a table that only a database trigger writes, so it cannot drift from the ledger.

## Step 2: outbound

Orders, reserving by the owner's strategy, picking, "not here", serials, issue, corrections, whole pallets.

- One issue closes the order. What was picked and not issued goes back.
- FEFO comes before the pick strategy, and expired goods are never reserved.
- "Both" for serial scanning means either the operator or an admin may scan.
- One lock per stock owner while stock changes. Simple and safe; split it per material if a very busy owner has to wait.

## Step 3: inbound

Announced deliveries (typed, or read from CSV text or a paste), receiving in parts or all at once, serials per pallet, putaway list.

- A file is sent as text (CSV or cells copied from a spreadsheet). Excel's own `.xlsx` is not read; saving as CSV or copying the cells works. Reversible: a reader for it would only have to produce the same rows.
- Column headings are a setting per owner (`delivery_columns`), with English and Bulgarian names by default, and can be overridden for one import.
- "1,200" is refused as a quantity, because it means 1200 in some countries and 1.2 in others.
- Unknown materials are created with the name from the file, or with the code as name.
- Who numbers pallets: `delivery` keeps the announced number, `generated` gives a new one (goods announced on one pallet stay together), `manual` makes the operator type it.
- Goods nobody announced can be received too. They become a line with 0 announced, so the difference is visible.
- Putaway uses the ordinary moves. The putaway list keeps every line of a mixed pallet until the pallet is empty, with the pieces left.

## Step 4: waves

Several orders with different recipients collected together, split by order, wave closed, orders issued in full or in part. Also cancelling an order and listing orders, which waves need.

- A wave belongs to one stock owner, because everything that changes stock takes that owner's lock and settings. Several owners means several waves.
- If less is collected than needed, the earliest planned orders are served first.
- A whole pallet collected for many orders stays whole; a part of one goes on a single new pallet.
- A wave closes only when everything collected is distributed, and its orders are issued only after that. Uncollected goods stay reserved and can still be picked per order.
- A cancelled order keeps its number, so importing that number again is still skipped.

## Step 5: lost goods and stock counts

"Found" while picking lost goods; counts per owner with serials, differences, corrections and a CSV of the differences.

- "Found" names where the goods were, how many are picked and how many stay. Together that is never more than what is lost.
- What the system expects is remembered when a location is counted, not when the count is opened or closed, so work can go on during a count. Closing applies the difference, not the counted number.
- If a count shows that reserved goods do not exist, their orders get other goods. If there are none, the count does not close and the error names the orders. Nothing is broken silently.
- A pallet counted on one place while the system has it on another: count both places. The error says which one.
- Counted serials that were already issued, or received and not seen, are reported. Missing ones are not deleted.

## Step 6: every setting acts

`crates/db/tests/settings.rs` lists every setting by name, runs the same work with each of its values and fails if two values give the same result, or if a setting has no case.

- New per owner: `process` switches the steps. Between picking and issue there are packing, external issue, wrapping and loading, always in this order; an order leaves only when the used ones are done. To pick more after packing, the step is undone first.
- Stock is always counted in pieces. With `units: packs` orders and deliveries may name a unit ("2 BOX"), and pick tasks also say how many packs to take.
- `location_entry: barcode` is checked where the code becomes a location (`locations/find`). A program that sends location ids directly is not stopped; the rule is against typing mistakes, not a lock.
- A pallet size with several places also takes the next positions on the shelf. Several ordinary pallets on one position stay allowed.
- Changed material code rules are applied to existing codes. If two materials would become one, the change is refused.
- Changed warehouse settings are refused while goods stand where the new layout has no place. Empty old locations stay in the list, but nothing can be put there.
- Labels number the pallets of an order; everything loose counts as one package.

## Step 7: access and events

Users with roles, sessions, API keys with permissions, the audit log, the stock ledger with authors, and webhooks.

- Permissions: `read`, `work`, `import`, `manage`, `audit`, `users`. Owner has all; admin all but `users`; operator `read` and `work`; auditor `read` and `audit`. Corrections, settings and closing a stock count need `manage`, so an operator cannot do them.
- Nobody can give away rights they do not have. The account always keeps one active owner.
- A session lasts 24 hours. Ten wrong passwords in a row lock the user for 15 minutes; an owner can unlock.
- Logging in needs the organization's id, because the database shows no organization to somebody who has not named it. The phone app should keep it from an invitation link or QR code.
- The audit log is written by the database itself, so no code path can forget it. It never contains passwords, tokens or webhook secrets.
- A user scans serial numbers in their own role; only an API key says for whom it scans.
- Webhooks are written in the same transaction as the change (outbox) and sent by a worker inside the server: 10 attempts over about three days, signed with HMAC-SHA256. An event can come twice, with the same `id`, and the order is not guaranteed.
- A webhook must be https and may not lead to a private address, also not through its name. `STOWRA_PRIVATE_WEBHOOKS=1` lifts that for local work.
- The worker logs in to the database as `stowra_worker`, which sees webhooks of all organizations and nothing else.

## Step 8: measuring work

Settings per warehouse: `norms` (seconds per task and per piece for each kind of work), `shifts` with breaks, `time_zone`, `record_gap_minutes`. `GET /v1/warehouses/{id}/performance?from&to` answers per person.

- No separate time tracking: everything comes from the ledger and the audit log, so it cannot disagree with them. One confirmed request is one task.
- Working time is the shifts in which the person left any record, without breaks. There is no clock-in yet, so somebody who came for half a shift is counted for all of it.
- `percent_of_role`: normed work per available hour against everybody in the same role together. Time written down as other work (`work-log`) is not available time.
- `recorded_seconds` is separate: the time between records at most `record_gap_minutes` apart. It is shown, and changes no percentage.
- Work without a norm is shown, but not measured. Corrections and moves to or from the lost stock location are no work.
- Only `manage` sees these numbers. Tell the staff that work is measured; in the EU that is an obligation of the employer.
- Work before step 7 has no author, so it is not measured.

## Step 9: readiness

- `GET /openapi.json` is made from the handlers themselves, so it cannot fall behind. Tests check that it is complete, and ask every request in it for a token and for its permission; requests added later are covered by themselves.
- Demo companies (`demo` binary): "Demo Logistics" with two stock owners (pallets with serial numbers; food with batches and expiry), and "Demo Sock Shop" without pallets, picking in waves. They are made only through the public API. Passwords are random for every seeding, because the repository is public.
- The demo found a fault in step 4: collected goods could not be split by order on the place where they lie, unless they went onto another pallet. A shop without pallets could not finish a wave. Fixed, with a test. Splitting in place leaves no movement, so it is not in the measured work.
- `docker-compose.yml` is for trying out on one computer, not for live use.
- CI in GitHub Actions: formatting, clippy and all tests with PostgreSQL 16.

## Step 10: speed and reliability

`cargo test --test million -- --ignored --nocapture` fills a database with 1,000,500 movements (345,000 pallets, 2,000 materials, 40,000 places, 20 people) and measures through the real code. It fails if the median of anything an operator waits for reaches 100 ms. CI runs it too.

Measured in a small cloud machine with 4 cores, unoptimized build, PostgreSQL 16 with default settings:

| | half under | 95% under |
|---|---|---|
| what is at a location | 2.0 ms | 3.0 ms |
| where a material is | 5.2 ms | 6.1 ms |
| receive goods | 4.2 ms | 5.7 ms |
| move a pallet | 5.6 ms | 7.7 ms |
| import and reserve an order of 5 lines | 44.8 ms | 72.4 ms |
| pick a line | 8.9 ms | 12.3 ms |
| issue an order | 15.1 ms | 18.2 ms |
| list of orders | 2.9 ms | 3.4 ms |
| newest 100 movements | 9.3 ms | 11.8 ms |
| audit log | 3.1 ms | 3.9 ms |
| performance report, 1 day / 31 days | 48 ms / 755 ms | 53 ms / 935 ms |
| compare all stock with the ledger | 3.2 s | |

Eight operators at once with goods of the same stock owner: 241 receipts per second. Different stock owners do not wait for each other.

- The cache of the stock is the `stock` table. The database itself updates it in the same transaction as the ledger, so there is no moment in which they differ. `GET /v1/stock-check` adds up the whole ledger and compares; a test changes the stock by hand and expects it to be found.
- Found by measuring and fixed: empty stock lines stayed forever, so the receiving zone got slower with every pallet that ever passed it; the search for goods used a slow index (131 ms instead of 45); the monthly report compared every record with every other (9 s instead of 0.8).
- The million is loaded without the stock trigger and the stock added up once at the end, because row by row it takes several minutes. All measured operations use the trigger.

## Final review

- Upgrading a database from step 2 with scanned serial numbers failed: migration 0003 could not see the order lines it needed. Fixed in the migration itself, because no real database existed yet. **From the first live database on, a published migration is never edited again; only new ones are added.** `upgrade.rs` now upgrades an old database with data on every run.
- An independent read of the whole code found no way to another organization's data and no way to gain rights, but 15 smaller faults. Fixed, with tests in `review.rs` and `access.rs`:
  - many password guesses at once got around the lock after 10 wrong ones;
  - two open stock counts of the same place corrected the same difference twice; now any correction of a place asks other open counts to count it again;
  - a stock count sent twice by a weak signal could turn moves in between into differences; it now takes an `id` like the other requests, and **the phone app must send one**;
  - "not here" also took goods already picked for other orders;
  - lost goods could be "found" in another warehouse, and the order could then not be cancelled;
  - switching an owner to no pallets blocked goods still on pallets;
  - a generated pallet number could repeat an old one from a supplier;
  - zone names in Cyrillic lower case never matched;
  - one piece from a wide pallet was treated as a wide pallet;
  - one stock owner with a huge import, or one webhook that never answers, could make all others wait. Imports take at most 5000 rows, waiting for a lock ends after 5 seconds with `503 busy`, and webhooks share the sender;
  - strange dates and characters gave an internal error;
  - changing warehouse settings now waits for work in progress.
- Left as it is: if the rules for material codes change in the very moment an order or delivery is imported, that import may still use the old rules.

## What remains

- **For Ervin to decide:** make the repository private (Stowra is to be sold, the code is public now); where to host in the EU, with separate live and test; the norms for each kind of work.
- Not built: reading `.xlsx` (CSV and pasted cells work), pallet labels at receiving, returns as a process of their own, waves with several stock owners, inviting users and resetting a forgotten password by e-mail, clocking in.
- Next: the web app in React and the offline phone app. Before going live: https in front of the API, backups with a tested restore, limits on requests per address, monitoring.
