//! An invented organization with one warehouse, one stock owner, one material.
#![allow(dead_code)] // each test file uses its own part

use chrono::NaiveDate;
use stowra_db::{
    Db, DbError, DeliveryView, OrderView, PickRequest, ReservationView, ScanRequest, StockFilter,
};
use stowra_domain::{
    Action, Delivery, Item, Location, LocationId, Material, Movement, MovementId, NewDeliveryLine,
    NewOrderLine, Order, OrderLineId, Organization, OrganizationId, Quantity, ReservationId, Role,
    StockOwner, StockOwnerSettings, Warehouse, WarehouseId, WarehouseSettings,
};

pub struct Demo {
    pub db: Db,
    pub org: OrganizationId,
    pub warehouse: WarehouseId,
    /// Levels 00, 10 and 20.
    pub a: LocationId,
    pub b: LocationId,
    pub c: LocationId,
    pub shipping: LocationId,
    pub receiving: LocationId,
    pub owner: StockOwner,
    pub item: Item,
}

impl Demo {
    pub async fn new(db: &Db) -> Self {
        Self::with(db, StockOwnerSettings::default()).await
    }

    pub async fn with(db: &Db, settings: StockOwnerSettings) -> Self {
        Self::in_warehouse(db, settings, WarehouseSettings::default()).await
    }

    /// Locations the warehouse settings do not allow are left out.
    pub async fn in_warehouse(
        db: &Db,
        settings: StockOwnerSettings,
        layout: WarehouseSettings,
    ) -> Self {
        let org = Organization::new("Demo Logistics").unwrap();
        db.create_organization(&org, "secret").await.unwrap();
        let warehouse = Warehouse::new(org.id, "Main", layout).unwrap();
        db.create_warehouse(&warehouse).await.unwrap();
        let owner = StockOwner::new(org.id, "Demo Shop", settings).unwrap();
        db.create_stock_owner(&owner).await.unwrap();
        let material = Material::new(&owner, "chair-1", "Chair").unwrap();
        db.create_material(&material).await.unwrap();
        let places = [
            "A-01-00-1",
            "A-01-10-1",
            "A-01-20-1",
            "SHIPPING",
            "RECEIVING",
        ]
        .map(|code| Location::new(&warehouse, code).ok());
        for place in places.iter().flatten() {
            db.create_location(place).await.unwrap();
        }
        let [a, b, c, shipping, receiving] =
            places.map(|place| place.map_or_else(LocationId::new, |place| place.id));
        Self {
            db: db.clone(),
            org: org.id,
            warehouse: warehouse.id,
            a,
            b,
            c,
            shipping,
            receiving,
            item: Item::new(owner.id, material.id, "", "", None).unwrap(),
            owner,
        }
    }

    /// One more location.
    pub async fn place(&self, code: &str) -> Result<LocationId, DbError> {
        let warehouse = self.db.warehouse(self.org, self.warehouse).await?;
        let place = Location::new(&warehouse, code)?;
        self.db.create_location(&place).await?;
        Ok(place.id)
    }

    pub async fn post(&self, quantity: i64, action: Action) -> Result<(), DbError> {
        self.post_as(MovementId::new(), quantity, action).await
    }

    pub async fn post_as(
        &self,
        id: MovementId,
        quantity: i64,
        action: Action,
    ) -> Result<(), DbError> {
        let quantity = Quantity::new(quantity).unwrap();
        let movement = Movement::new(self.item.clone(), quantity, action).unwrap();
        let posted = self
            .db
            .post_movement(self.org, self.warehouse, id, &movement);
        posted.await.map(drop)
    }

    /// Returns the pallet the goods arrived on.
    pub async fn post_item(
        &self,
        hu: &str,
        batch: &str,
        quantity: i64,
        action: Action,
    ) -> Result<Option<String>, DbError> {
        let Item {
            stock_owner_id,
            material_id,
            ..
        } = self.item;
        let item = Item::new(stock_owner_id, material_id, hu, batch, None).unwrap();
        let movement = Movement::new(item, Quantity::new(quantity).unwrap(), action).unwrap();
        self.db
            .post_movement(self.org, self.warehouse, MovementId::new(), &movement)
            .await
    }

    pub async fn put(&self, to: LocationId, hu: &str, batch: &str, quantity: i64) {
        self.post_item(hu, batch, quantity, Action::Receipt { to })
            .await
            .unwrap();
    }

    pub async fn receive(&self, quantity: i64) {
        self.put(self.a, "", "", quantity).await;
    }

    pub fn a_to_b(&self) -> Action {
        Action::Move {
            from: self.a,
            to: self.b,
        }
    }

    pub async fn order(
        &self,
        number: &str,
        batch: Option<&str>,
        quantity: i64,
    ) -> Result<OrderView, DbError> {
        let line = NewOrderLine {
            material: "Chair-1".into(),
            batch: batch.map(Into::into),
            quantity,
            unit: None,
        };
        self.order_lines(number, &[line]).await
    }

    /// Each order number has its own recipient.
    pub async fn order_lines(
        &self,
        number: &str,
        lines: &[NewOrderLine],
    ) -> Result<OrderView, DbError> {
        let (wh, recipient) = (self.warehouse, format!("Client of {number}"));
        let date = NaiveDate::from_ymd_opt(2030, 1, 1).unwrap();
        let order = Order::new(wh, &self.owner, number, &recipient, date, lines).unwrap();
        let (id, _) = self.db.import_order(self.org, &order).await?;
        self.db.order(self.org, id).await
    }

    pub async fn reload(&self, order: &OrderView) -> OrderView {
        self.db.order(self.org, order.id).await.unwrap()
    }

    pub fn pick_of(&self, reservation: &ReservationView, quantity: i64) -> PickRequest {
        PickRequest {
            id: None,
            reservation_id: ReservationId(reservation.id),
            quantity,
            to_location_id: self.shipping,
            to_hu: None,
            from: None,
        }
    }

    /// Picks everything that is reserved.
    pub async fn pick_all(&self, order: &OrderView) {
        for reservation in order.reservations.iter().filter(|r| !r.picked) {
            let request = self.pick_of(reservation, reservation.quantity);
            self.db.pick(self.org, order.id, &request).await.unwrap();
        }
    }

    pub async fn scan(
        &self,
        order: &OrderView,
        scanned_by: Role,
        serials: &[&str],
    ) -> Result<(), DbError> {
        let request = ScanRequest {
            order_line_id: OrderLineId(order.lines[0].id),
            scanned_by,
            serials: serials.iter().map(|s| s.to_string()).collect(),
        };
        self.db.scan_serials(self.org, order.id, &request).await
    }

    /// (on hand, reserved)
    pub async fn at(&self, location: LocationId) -> (i64, i64) {
        let rows = self
            .db
            .stock(self.org, StockFilter::Location(location))
            .await
            .unwrap();
        rows.iter()
            .fold((0, 0), |(q, r), row| (q + row.quantity, r + row.reserved))
    }

    /// `(location code, on hand)` of everything, by code.
    pub async fn everywhere(&self) -> Vec<(String, i64)> {
        let filter = StockFilter::Material(self.item.material_id);
        let rows = self.db.stock(self.org, filter).await.unwrap();
        rows.into_iter()
            .map(|row| (row.location_code, row.quantity))
            .collect()
    }

    /// Recomputes stock from the ledger and compares line by line.
    pub async fn assert_stock_agrees_with_ledger(&self) {
        let mut tx = self.db.begin(self.org).await.unwrap();
        let wrong: i64 = sqlx::query_scalar(
            "WITH ledger AS (
                 SELECT location_id, material_id, hu, batch, expiry, sum(quantity)::bigint AS quantity
                 FROM (SELECT to_location_id AS location_id, material_id, to_hu AS hu, batch,
                              expiry, quantity
                       FROM movement WHERE to_location_id IS NOT NULL
                       UNION ALL
                       SELECT from_location_id, material_id, hu, batch, expiry, -quantity
                       FROM movement WHERE from_location_id IS NOT NULL) legs
                 GROUP BY 1, 2, 3, 4, 5 HAVING sum(quantity) <> 0),
             current AS (SELECT location_id, material_id, hu, batch, expiry, quantity FROM stock
                         WHERE quantity <> 0)
             SELECT count(*) FROM ((TABLE ledger EXCEPT TABLE current)
                                   UNION ALL (TABLE current EXCEPT TABLE ledger)) d",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(wrong, 0, "stock and ledger disagree");
    }
}

pub fn row(material: &str, hu: &str, quantity: i64, serials: &[&str]) -> NewDeliveryLine {
    NewDeliveryLine {
        material: material.into(),
        hu: Some(hu.into()),
        quantity: Some(quantity),
        serials: serials.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

pub async fn announce(
    demo: &Demo,
    number: &str,
    rows: &[NewDeliveryLine],
) -> Result<DeliveryView, DbError> {
    let delivery = Delivery::new(demo.warehouse, &demo.owner, number, "", None, rows).unwrap();
    let (id, _) = demo.db.import_delivery(demo.org, &delivery).await?;
    demo.db.delivery(demo.org, id).await
}
