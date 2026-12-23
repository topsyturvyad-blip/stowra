use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use stowra_domain::{
    Action, ArriveOn, Error, Item, Location, LocationId, LocationKind, Movement, MovementId,
    OrderLineId, OrganizationId, Reservation, ReservationId, ResolvedLocation, StockLine,
    StockOwner, StockOwnerId, Warehouse, WarehouseId,
};
use uuid::Uuid;

use crate::{Db, DbError, Result, load_stock_owner, load_warehouse};

/// One change of a stock owner's goods in one warehouse: a transaction that
/// holds the owner's lock, so nobody else changes or promises the same stock.
pub(crate) struct Work {
    pub tx: Transaction<'static, Postgres>,
    pub org: OrganizationId,
    pub warehouse: Warehouse,
    pub owner: StockOwner,
}

/// What a movement led to.
pub(crate) struct Moved {
    /// The pallet the goods arrived on.
    pub to_hu: Option<String>,
    /// The reservations that went along, on their new stock line.
    pub carried: Vec<ReservationId>,
}

/// What happens to a reservation when its goods go somewhere. Picked goods
/// remember the location and pallet they came from.
#[derive(Clone, Copy)]
pub(crate) enum Becomes<'a> {
    Same,
    Picked(LocationId, Option<&'a str>),
    /// Picked, but still mixed with the rest of the wave.
    Collected(LocationId, Option<&'a str>),
    Distributed,
}

impl Db {
    /// Begins a transaction for a request with this id. `None` means that the
    /// very same request was carried out before and must not be done again.
    pub(crate) async fn begin_once(
        &self,
        org: OrganizationId,
        id: Option<Uuid>,
        payload: Value,
    ) -> Result<Option<Transaction<'static, Postgres>>> {
        let mut tx = self.begin(org).await?;
        let Some(id) = id else {
            return Ok(Some(tx));
        };
        let inserted = sqlx::query(
            "INSERT INTO request (organization_id, id, payload) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(org.0)
        .bind(id)
        .bind(&payload)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 1 {
            return Ok(Some(tx));
        }
        let same: bool = sqlx::query_scalar("SELECT payload = $2 FROM request WHERE id = $1")
            .bind(id)
            .bind(&payload)
            .fetch_one(&mut *tx)
            .await?;
        if same {
            Ok(None)
        } else {
            Err(DbError::AlreadyExists("a different request with this id"))
        }
    }
}

impl Work {
    pub async fn start(
        mut tx: Transaction<'static, Postgres>,
        org: OrganizationId,
        warehouse: WarehouseId,
        owner: StockOwnerId,
    ) -> Result<Self> {
        // shortcut: one lock per stock owner, go per material if a very busy owner has to wait
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(owner.0.to_string())
            .execute(&mut *tx)
            .await?;
        // The settings stay as they are until this work is done.
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 3))")
            .bind(warehouse.0.to_string())
            .execute(&mut *tx)
            .await?;
        Ok(Self {
            org,
            warehouse: load_warehouse(&mut tx, org, warehouse).await?,
            owner: load_stock_owner(&mut tx, org, owner).await?,
            tx,
        })
    }

    pub async fn commit(self) -> Result<()> {
        Ok(self.tx.commit().await?)
    }

    /// Writes one movement to the ledger; the database updates current stock,
    /// and the reservations follow the goods.
    pub async fn apply(&mut self, id: MovementId, movement: &Movement) -> Result<Moved> {
        let item = &movement.item;
        let (from, to) = (movement.action.from(), movement.action.to());
        let source = match from {
            Some(from) => self.stock_line(from, item).await?.1,
            None => StockLine::default(),
        };
        let leaving = movement.leave(&source)?;
        let to_hu = match (from, to) {
            (_, None) => None,
            (None, Some(_)) => item.hu.clone(),
            (Some(_), Some(_)) => self.arrive_on(movement).await?,
        };
        if let Some(to) = to {
            self.check_place(to, movement, to_hu.as_deref()).await?;
        }
        if let Action::CorrectionUp { at, .. } | Action::CorrectionDown { at, .. } =
            &movement.action
        {
            self.count_again(*at).await?;
        }
        let (kind, reservation, reason) = match &movement.action {
            Action::Receipt { .. } => ("receipt", None, None),
            Action::Move { .. } => ("move", None, None),
            Action::Pick { reservation, .. } => ("pick", Some(reservation), None),
            Action::Collect { reservation, .. } => ("collect", Some(reservation), None),
            Action::Distribute { reservation, .. } => ("distribute", Some(reservation), None),
            Action::Issue { reservation, .. } => ("issue", Some(reservation), None),
            Action::CorrectionUp { reason, .. } | Action::CorrectionDown { reason, .. } => {
                ("correction", None, Some(reason))
            }
        };
        let order_line = source
            .reservations
            .iter()
            .find(|r| Some(&r.id) == reservation)
            .map(|r| r.order_line_id.0);

        sqlx::query(
            "INSERT INTO movement (organization_id, id, warehouse_id, kind, stock_owner_id,
                 material_id, hu, batch, expiry, from_location_id, to_location_id, quantity,
                 order_line_id, reason, to_hu, delivery_line_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(self.org.0)
        .bind(id.0)
        .bind(self.warehouse.id.0)
        .bind(kind)
        .bind(item.stock_owner_id.0)
        .bind(item.material_id.0)
        .bind(&item.hu)
        .bind(&item.batch)
        .bind(item.expiry)
        .bind(from.map(|id| id.0))
        .bind(to.map(|id| id.0))
        .bind(movement.quantity.get())
        .bind(order_line)
        .bind(reason)
        .bind(&to_hu)
        .bind(movement.delivery_line_id.map(|id| id.0))
        .execute(&mut *self.tx)
        .await?;

        let mut carried = vec![];
        if !leaving.is_empty() {
            let destination = match to {
                Some(to) => {
                    let arrived = Item {
                        hu: to_hu.clone(),
                        ..item.clone()
                    };
                    self.stock_line(to, &arrived).await?.0
                }
                None => None,
            };
            let origin = item.hu.as_deref();
            let becomes = match &movement.action {
                Action::Pick { from, .. } => Becomes::Picked(*from, origin),
                Action::Collect { from, .. } => Becomes::Collected(*from, origin),
                Action::Distribute { .. } => Becomes::Distributed,
                _ => Becomes::Same,
            };
            for (reservation, quantity) in leaving {
                carried.extend(
                    self.carry(reservation, quantity, destination, becomes)
                        .await?,
                );
            }
        }
        Ok(Moved { to_hu, carried })
    }

    /// A location of this warehouse that its settings still allow.
    pub async fn place(&mut self, to: LocationId) -> Result<ResolvedLocation> {
        let code: Option<String> =
            sqlx::query_scalar("SELECT code FROM location WHERE id = $1 AND warehouse_id = $2")
                .bind(to.0)
                .bind(self.warehouse.id.0)
                .fetch_optional(&mut *self.tx)
                .await?;
        let code = code.ok_or(DbError::NotFound("location"))?;
        Ok(self.warehouse.settings.resolve(&code)?)
    }

    /// The stock of a location was corrected, so what open counts say about it
    /// is no longer true: their difference would be corrected a second time.
    async fn count_again(&mut self, at: LocationId) -> Result<()> {
        const OPEN: &str = "count_id IN (SELECT id FROM stock_count
                                         WHERE stock_owner_id = $2 AND status = 'open')";
        for sql in [
            "DELETE FROM count_line",
            "UPDATE count_place SET counted_at = NULL",
        ] {
            let sql = format!("{sql} WHERE location_id = $1 AND {OPEN}");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(at.0)
                .bind(self.owner.id.0)
                .execute(&mut *self.tx)
                .await?;
        }
        Ok(())
    }

    /// Is `to` still a place of this warehouse, and is it free? A wide pallet
    /// also takes the next places on the shelf.
    async fn check_place(
        &mut self,
        to: LocationId,
        movement: &Movement,
        hu: Option<&str>,
    ) -> Result<()> {
        let place = self.place(to).await?;
        if matches!(movement.action, Action::Receipt { .. })
            && !self.owner.settings.process.putaway
            && place.kind == LocationKind::Receiving
        {
            return Err(DbError::Rule(Error::NotPossible {
                problem: "this stock owner has no putaway, so receive onto the final place",
            }));
        }
        self.check_neighbours(&place, hu).await
    }

    pub async fn check_neighbours(
        &mut self,
        place: &ResolvedLocation,
        hu: Option<&str>,
    ) -> Result<()> {
        let sizes = self.warehouse.settings.pallet_sizes.iter();
        let widest = sizes.map(|size| size.places).max().unwrap_or(1);
        let position = place.parts.as_ref().and_then(|parts| parts.position);
        let Some(position) = position.filter(|_| widest > 1) else {
            return Ok(());
        };
        // Pallets of two owners may be put side by side at the same moment.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 1))")
            .bind(self.warehouse.id.0.to_string())
            .execute(&mut *self.tx)
            .await?;
        let size: Option<String> =
            sqlx::query_scalar("SELECT size FROM pallet WHERE stock_owner_id = $1 AND hu = $2")
                .bind(self.owner.id.0)
                .bind(hu)
                .fetch_optional(&mut *self.tx)
                .await?;
        let settings = &self.warehouse.settings;
        let last = position + settings.places_of(size.as_deref()) - 1;
        let code_of = |p| settings.location_template.at_position(&place.code, p);
        for p in position + 1..=last {
            settings.resolve(&code_of(p))?;
        }
        let around: Vec<(u32, String)> = (position.saturating_sub(widest - 1).max(1)..=last)
            .filter(|p| *p != position)
            .map(|p| (p, code_of(p)))
            .collect();
        let codes: Vec<&str> = around.iter().map(|(_, code)| code.as_str()).collect();
        let standing: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT DISTINCT c.code, p.size
             FROM location c
             JOIN stock s ON s.organization_id = c.organization_id AND s.location_id = c.id
             LEFT JOIN pallet p ON p.organization_id = s.organization_id
                               AND p.stock_owner_id = s.stock_owner_id AND p.hu = s.hu
             WHERE c.warehouse_id = $1 AND c.code = ANY ($2) AND s.quantity > 0
               AND (s.stock_owner_id, s.hu) IS DISTINCT FROM ($3, $4)",
        )
        .bind(self.warehouse.id.0)
        .bind(&codes)
        .bind(self.owner.id.0)
        .bind(hu)
        .fetch_all(&mut *self.tx)
        .await?;
        for (location, size) in standing {
            let first = around.iter().find(|(_, code)| *code == location);
            let first = first.map_or(0, |(p, _)| *p);
            let places = self.warehouse.settings.places_of(size.as_deref());
            if first <= last && position < first + places {
                return Err(DbError::Rule(Error::PlaceTaken { location }));
            }
        }
        Ok(())
    }

    /// The pallet these goods will arrive on.
    pub async fn arrive_on(&mut self, movement: &Movement) -> Result<Option<String>> {
        let hu = movement.item.hu.as_deref();
        let on_pallet: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(quantity), 0)::bigint FROM stock
             WHERE stock_owner_id = $1 AND hu = $2",
        )
        .bind(self.owner.id.0)
        .bind(hu)
        .fetch_one(&mut *self.tx)
        .await?;
        let whole = on_pallet == movement.quantity.get();
        let chosen = movement.to_hu.as_deref();
        match self.owner.settings.arrive_on(hu, whole, chosen)? {
            ArriveOn::Pallet(hu) => Ok(Some(hu)),
            ArriveOn::Loose => Ok(None),
            ArriveOn::NewPallet => Ok(Some(self.new_pallet_number().await?)),
        }
    }

    /// The next number this owner has never used.
    pub async fn new_pallet_number(&mut self) -> Result<String> {
        loop {
            let hu: String = sqlx::query_scalar(
                "UPDATE stock_owner SET last_pallet_number = last_pallet_number + 1
                 WHERE id = $1 RETURNING 'P' || last_pallet_number",
            )
            .bind(self.owner.id.0)
            .fetch_one(&mut *self.tx)
            .await?;
            let used: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM movement WHERE stock_owner_id = $1 AND to_hu = $2)
                     OR EXISTS (SELECT FROM pallet WHERE stock_owner_id = $1 AND hu = $2)
                     OR EXISTS (SELECT FROM delivery_line l
                                JOIN delivery d ON d.organization_id = l.organization_id
                                               AND d.id = l.delivery_id
                                WHERE l.hu = $2 AND d.stock_owner_id = $1)",
            )
            .bind(self.owner.id.0)
            .bind(&hu)
            .fetch_one(&mut *self.tx)
            .await?;
            if !used {
                return Ok(hu);
            }
        }
    }

    /// The stock line of `item` on `location`: its id, if it exists, and content.
    pub async fn stock_line(
        &mut self,
        location: LocationId,
        item: &Item,
    ) -> Result<(Option<Uuid>, StockLine)> {
        let line: Option<(Uuid, i64)> = sqlx::query_as(
            "SELECT id, quantity FROM stock
             WHERE location_id = $1 AND stock_owner_id = $2 AND material_id = $3
               AND hu IS NOT DISTINCT FROM $4 AND batch IS NOT DISTINCT FROM $5
               AND expiry IS NOT DISTINCT FROM $6",
        )
        .bind(location.0)
        .bind(item.stock_owner_id.0)
        .bind(item.material_id.0)
        .bind(&item.hu)
        .bind(&item.batch)
        .bind(item.expiry)
        .fetch_optional(&mut *self.tx)
        .await?;
        let Some((id, on_hand)) = line else {
            return Ok((None, StockLine::default()));
        };
        let reservations: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
            "SELECT id, order_line_id, quantity FROM reservation
             WHERE stock_id = $1
             -- What is picked for an order is the last to be taken away from it.
             ORDER BY picked_from_location_id IS NOT NULL, created_at, id",
        )
        .bind(id)
        .fetch_all(&mut *self.tx)
        .await?;
        let reservations = reservations
            .into_iter()
            .map(|(id, line, quantity)| Reservation {
                id: ReservationId(id),
                order_line_id: OrderLineId(line),
                quantity,
            })
            .collect();
        Ok((
            Some(id),
            StockLine {
                on_hand,
                reservations,
            },
        ))
    }

    /// `created_at` is given when an older promise finds a new place, so that
    /// it keeps its turn.
    pub async fn insert_reservation(
        &mut self,
        line: OrderLineId,
        stock_id: Uuid,
        quantity: i64,
        created_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO reservation
                 (organization_id, id, stock_id, order_line_id, quantity, created_at)
             VALUES ($1, $2, $3, $4, $5, coalesce($6, now()))",
        )
        .bind(self.org.0)
        .bind(ReservationId::new().0)
        .bind(stock_id)
        .bind(line.0)
        .bind(quantity)
        .bind(created_at)
        .execute(&mut *self.tx)
        .await?;
        Ok(())
    }

    /// Takes `quantity` off a reservation and puts it on the `destination`
    /// stock line; without a destination the goods have left and it is
    /// fulfilled.
    pub async fn carry(
        &mut self,
        reservation: ReservationId,
        quantity: i64,
        destination: Option<Uuid>,
        becomes: Becomes<'_>,
    ) -> Result<Option<ReservationId>> {
        let (origin, distributed) = match becomes {
            Becomes::Same => (None, None),
            Becomes::Picked(from, hu) => (Some((from, hu)), Some(true)),
            Becomes::Collected(from, hu) => (Some((from, hu)), Some(false)),
            Becomes::Distributed => (None, Some(true)),
        };
        let carried = destination.map(|_| ReservationId::new());
        if let Some(new) = carried {
            sqlx::query(
                "INSERT INTO reservation (organization_id, id, stock_id, order_line_id, quantity,
                     created_at, picked_from_location_id, picked_from_hu, distributed)
                 SELECT organization_id, $2, $3, order_line_id, $4, created_at,
                        coalesce($5, picked_from_location_id),
                        CASE WHEN $5 IS NULL THEN picked_from_hu ELSE $6 END,
                        coalesce($7, distributed)
                 FROM reservation WHERE id = $1",
            )
            .bind(reservation.0)
            .bind(new.0)
            .bind(destination)
            .bind(quantity)
            .bind(origin.map(|(location, _)| location.0))
            .bind(origin.and_then(|(_, hu)| hu))
            .bind(distributed)
            .execute(&mut *self.tx)
            .await?;
        }
        self.shrink_reservation(reservation.0, quantity).await?;
        Ok(carried)
    }

    /// Takes `quantity` off a reservation; an empty one disappears.
    pub async fn shrink_reservation(&mut self, id: Uuid, quantity: i64) -> Result<()> {
        let emptied = sqlx::query("DELETE FROM reservation WHERE id = $1 AND quantity = $2")
            .bind(id)
            .bind(quantity)
            .execute(&mut *self.tx)
            .await?;
        if emptied.rows_affected() == 0 {
            sqlx::query("UPDATE reservation SET quantity = quantity - $2 WHERE id = $1")
                .bind(id)
                .bind(quantity)
                .execute(&mut *self.tx)
                .await?;
        }
        Ok(())
    }

    /// The lost-stock location of the settings, created when first needed.
    pub async fn lost_location(&mut self) -> Result<LocationId> {
        let lost = Location::new(
            &self.warehouse,
            &self.warehouse.settings.lost_stock_location,
        )?;
        sqlx::query(
            "INSERT INTO location (organization_id, warehouse_id, id, code)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(self.org.0)
        .bind(self.warehouse.id.0)
        .bind(lost.id.0)
        .bind(&lost.code)
        .execute(&mut *self.tx)
        .await?;
        let id =
            sqlx::query_scalar("SELECT id FROM location WHERE warehouse_id = $1 AND code = $2")
                .bind(self.warehouse.id.0)
                .bind(&lost.code)
                .fetch_one(&mut *self.tx)
                .await?;
        Ok(LocationId(id))
    }
}
