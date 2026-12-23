//! Demo data: two invented companies, made only through the API, the way a
//! real customer would do it.

use std::error::Error;

use chrono::{TimeDelta, Utc};
use reqwest::Client;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

struct Api {
    client: Client,
    url: String,
    token: String,
}

impl Api {
    async fn send(&self, method: &str, path: &str, body: Value) -> Result<Value> {
        let answer = self
            .client
            .request(method.parse()?, format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await?;
        let status = answer.status();
        let text = answer.text().await?;
        if !status.is_success() {
            return Err(format!("{method} {path} answered {status}: {text}").into());
        }
        Ok(match text.as_str() {
            "" => Value::Null,
            text => serde_json::from_str(text)?,
        })
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.send("POST", path, body).await
    }

    async fn get(&self, path: &str) -> Result<Value> {
        self.send("GET", path, Value::Null).await
    }

    fn with(&self, token: &Value) -> Self {
        Self {
            client: self.client.clone(),
            url: self.url.clone(),
            token: text(token),
        }
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

struct Company {
    api: Api,
    organization: Value,
    warehouse: String,
    password: String,
}

impl Company {
    /// The organization, one user in each role, and an empty warehouse.
    async fn new(platform: &Api, name: &str, settings: Value) -> Result<Self> {
        let organization = platform
            .post("/v1/organizations", json!({ "name": name }))
            .await?;
        let api = platform.with(&organization["api_key"]);
        // Every seeding gets its own, because this code is public.
        let password = crate::auth::new_secret()[..16].to_owned();
        for (login, name, role) in [
            ("owner", "Olivia Owner", "owner"),
            ("admin", "Adam Admin", "admin"),
            ("operator", "Otto Operator", "operator"),
            ("auditor", "Ada Auditor", "auditor"),
        ] {
            let user = json!({ "login": login, "name": name, "role": role, "password": password });
            api.post("/v1/users", user).await?;
        }
        let warehouse = json!({ "name": format!("{name}, main warehouse"), "settings": settings });
        let warehouse = api.post("/v1/warehouses", warehouse).await?;
        Ok(Self {
            organization: organization["id"].clone(),
            warehouse: format!("/v1/warehouses/{}", text(&warehouse["id"])),
            password,
            api,
        })
    }

    async fn log_in(&self, login: &str) -> Result<Api> {
        let body = json!({ "organization_id": self.organization, "login": login,
                           "password": self.password });
        let session = self.api.post("/v1/login", body).await?;
        Ok(self.api.with(&session["token"]))
    }

    async fn place(&self, code: &str) -> Result<Value> {
        let path = format!("{}/locations", self.warehouse);
        let place = self.api.post(&path, json!({ "code": code })).await?;
        Ok(place["id"].clone())
    }

    async fn racks(&self, zone: &str, columns: u32) -> Result<Vec<Value>> {
        let mut places = vec![];
        for column in 1..=columns {
            for level in ["00", "10", "20"] {
                places.push(self.place(&format!("{zone}-{column:02}-{level}-1")).await?);
            }
        }
        Ok(places)
    }

    async fn stock_owner(&self, name: &str, settings: Value) -> Result<Value> {
        let body = json!({ "name": name, "settings": settings });
        let owner = self.api.post("/v1/stock-owners", body).await?;
        Ok(owner["id"].clone())
    }

    /// Announces a delivery and receives all of it.
    async fn deliver(
        &self,
        by: &Api,
        owner: &Value,
        number: &str,
        table: &str,
        to: &Value,
    ) -> Result<()> {
        let body = json!({ "stock_owner_id": owner, "number": number, "supplier": "Demo Supplier",
                           "planned_date": Utc::now().date_naive(), "table": table });
        let path = format!("{}/deliveries", self.warehouse);
        let delivery = self.api.post(&path, body).await?;
        let path = format!("/v1/deliveries/{}", text(&delivery["id"]));
        let all = json!({ "to_location_id": to });
        by.post(&format!("{path}/receive"), all).await?;
        by.post(&format!("{path}/close"), json!({})).await?;
        Ok(())
    }

    async fn order(
        &self,
        owner: &Value,
        number: &str,
        recipient: &str,
        lines: Value,
    ) -> Result<Value> {
        let day = Utc::now().date_naive() + TimeDelta::days(1);
        let body = json!({ "stock_owner_id": owner, "number": number, "recipient": recipient,
                           "planned_date": day, "lines": lines });
        self.api
            .post(&format!("{}/orders", self.warehouse), body)
            .await
    }

    fn logins(&self, name: &str) -> String {
        format!(
            "{name}\n  organization_id: {}\n  API key: {}\n  \
             logins owner, admin, operator, auditor; password: {}\n",
            text(&self.organization),
            self.api.token,
            self.password
        )
    }
}

/// Adds the demo companies to the server at `url`; returns how to log in.
/// Every call adds new ones and touches nothing that is there.
pub async fn seed(url: &str, admin_token: &str) -> Result<String> {
    let platform = Api {
        client: Client::new(),
        url: url.trim_end_matches('/').to_owned(),
        token: admin_token.to_owned(),
    };
    let logistics = logistics(&platform).await?;
    let shop = shop(&platform).await?;
    Ok(format!("{logistics}\n{shop}"))
}

/// Keeps goods of others: pallets with serial numbers, and food with expiry.
async fn logistics(platform: &Api) -> Result<String> {
    let name = "Demo Logistics";
    let settings = json!({
        "time_zone": "Europe/Sofia",
        "shifts": [
            { "name": "morning", "start": "06:00:00", "end": "14:00:00",
              "breaks": [{ "start": "10:00:00", "end": "10:30:00" }] },
            { "name": "afternoon", "start": "14:00:00", "end": "22:00:00",
              "breaks": [{ "start": "18:00:00", "end": "18:30:00" }] },
        ],
        "norms": [
            { "work": "receipt", "seconds_per_task": 120 },
            { "work": "move", "seconds_per_task": 90 },
            { "work": "pick", "seconds_per_task": 60, "seconds_per_piece": 5 },
            { "work": "serial_scan", "seconds_per_task": 5, "seconds_per_piece": 4 },
        ],
    });
    let company = Company::new(platform, name, settings).await?;
    let operator = company.log_in("operator").await?;
    let receiving = company.place("RECEIVING").await?;
    let shipping = company.place("SHIPPING").await?;
    let racks = company.racks("A", 4).await?;

    let drills = json!({
        "pallets": "required", "pallet_number_source": "delivery",
        "serials": "required_at_issue", "serials_scanned_by": "both",
        "pick_strategy": ["whole_pallet", "smallest_covering_pallet", "lowest_level"],
        "wrapping": true, "labels": true,
    });
    let drills = company.stock_owner("Polar Drills (demo)", drills).await?;
    let mut table = "material;name;quantity;pallet;serial\n".to_owned();
    for (pallet, from, to) in [("PD-0001", 1, 8), ("PD-0002", 9, 12)] {
        for serial in from..=to {
            table += &format!("DRILL-18V;Cordless drill 18 V;1;{pallet};PD18-{serial:04}\n");
        }
    }
    company
        .deliver(&operator, &drills, "PD-IN-1", &table, &receiving)
        .await?;
    for (hu, place) in [("PD-0001", &racks[0]), ("PD-0002", &racks[1])] {
        let body = json!({ "stock_owner_id": drills, "hu": hu, "to_location_id": place });
        let path = format!("{}/pallet-moves", company.warehouse);
        operator.post(&path, body).await?;
    }

    let food = json!({
        "pallets": "optional", "batches": "yes", "expiry": "fefo", "partial_issue": true,
    });
    let food = company
        .stock_owner("Green Olive Foods (demo)", food)
        .await?;
    let day = |days| (Utc::now() + TimeDelta::days(days)).format("%Y-%m-%d");
    let table = format!(
        "material;name;quantity;batch;expiry\n\
         OLIVES-1KG;Green olives 1 kg;200;L-101;{}\n\
         OLIVES-1KG;Green olives 1 kg;300;L-102;{}\n\
         OIL-500;Olive oil 500 ml;120;L-201;{}\n",
        day(60),
        day(240),
        day(400)
    );
    company
        .deliver(&operator, &food, "GO-IN-1", &table, &receiving)
        .await?;

    // One order goes all the way out, two are waiting for the operators.
    let lines = json!([{ "material": "DRILL-18V", "quantity": 4 }]);
    let order = company.order(&drills, "PD-1001", "Demo Tools Shop", lines);
    let order = order.await?;
    let path = format!("/v1/orders/{}", text(&order["id"]));
    for task in list(&order["reservations"]) {
        let pick = json!({ "reservation_id": task["id"], "quantity": task["quantity"],
                           "to_location_id": shipping });
        operator.post(&format!("{path}/picks"), pick).await?;
    }
    let serials: Vec<String> = (9..=12).map(|serial| format!("PD18-{serial:04}")).collect();
    let scan = json!({ "order_line_id": order["lines"][0]["id"], "serials": serials });
    operator.post(&format!("{path}/serials"), scan).await?;
    let wrapped = json!({ "step": "wrapping" });
    operator.post(&format!("{path}/steps"), wrapped).await?;
    operator.post(&format!("{path}/issue"), json!({})).await?;
    let lines = json!([{ "material": "DRILL-18V", "quantity": 3 }]);
    company
        .order(&drills, "PD-1002", "Demo Builders", lines)
        .await?;
    let lines = json!([{ "material": "OLIVES-1KG", "quantity": 250 },
                       { "material": "OIL-500", "quantity": 24 }]);
    company
        .order(&food, "GO-501", "Demo Supermarket", lines)
        .await?;
    Ok(company.logins(name))
}

/// Sells online: no pallets, small orders picked in waves.
async fn shop(platform: &Api) -> Result<String> {
    let name = "Demo Sock Shop";
    let settings = json!({
        "time_zone": "Europe/Berlin",
        "zones": [{ "code": "RECEIVING", "kind": "receiving" },
                  { "code": "PACKING", "kind": "packing" },
                  { "code": "SHIPPING", "kind": "shipping" }],
        "norms": [{ "work": "collect", "seconds_per_task": 20, "seconds_per_piece": 3 },
                  { "work": "packing", "seconds_per_task": 90 }],
    });
    let company = Company::new(platform, name, settings).await?;
    let operator = company.log_in("operator").await?;
    let packing = company.place("PACKING").await?;
    company.place("RECEIVING").await?;
    company.place("SHIPPING").await?;
    let shelves = company.racks("S", 2).await?;

    let settings = json!({
        "pallets": "none", "units": "packs", "labels": true,
        "process": { "advance_notice": true, "putaway": false, "picking": "wave",
                     "distribution": true, "packing": true, "external_issue": false,
                     "delivery_note": true, "loading": false },
    });
    let owner = company.stock_owner("Sock Shop (demo)", settings).await?;
    let path = format!("/v1/stock-owners/{}/materials", text(&owner));
    for (i, (code, name)) in [
        ("SOCK-RED-M", "Red socks, size M"),
        ("SOCK-BLUE-M", "Blue socks, size M"),
        ("SOCK-DOTS-L", "Dotted socks, size L"),
    ]
    .into_iter()
    .enumerate()
    {
        let new = json!({ "code": code, "name": name });
        let material = company.api.post(&path, new).await?;
        let units = format!("/v1/materials/{}/units", text(&material["id"]));
        let box_of_ten = json!([{ "code": "BOX", "pieces": 10 }]);
        company.api.send("PUT", &units, box_of_ten).await?;
        let table = format!("material;quantity;unit\n{code};{};BOX\n", 5 + i);
        let number = format!("SS-IN-{}", i + 1);
        company
            .deliver(&operator, &owner, &number, &table, &shelves[i])
            .await?;
    }

    let mut orders = vec![];
    for (number, recipient, lines) in [
        (
            "W-1",
            "Demo Customer 1",
            json!([{ "material": "SOCK-RED-M", "quantity": 2 }]),
        ),
        (
            "W-2",
            "Demo Customer 2",
            json!([{ "material": "SOCK-RED-M", "quantity": 1 },
                   { "material": "SOCK-BLUE-M", "quantity": 3 }]),
        ),
        (
            "W-3",
            "Demo Customer 3",
            json!([{ "material": "SOCK-DOTS-L", "quantity": 1 }]),
        ),
    ] {
        let order = company.order(&owner, number, recipient, lines).await?;
        orders.push(order["id"].clone());
    }
    // The first two are collected together and split again; the third waits.
    let wave = json!({ "stock_owner_id": owner, "order_ids": orders[..2] });
    let wave = operator
        .post(&format!("{}/waves", company.warehouse), wave)
        .await?;
    let path = format!("/v1/waves/{}", text(&wave["id"]));
    for line in list(&wave["to_collect"]) {
        let body = json!({ "from_location_id": line["location_id"],
                           "material_id": line["material_id"], "quantity": line["quantity"],
                           "to_location_id": packing });
        operator.post(&format!("{path}/collect"), body).await?;
    }
    for line in list(&operator.get(&path).await?["to_distribute"]) {
        let body = json!({ "reservation_id": line["reservation_id"], "to_location_id": packing,
                           "quantity": line["quantity"] });
        operator.post(&format!("{path}/distribute"), body).await?;
    }
    operator.post(&format!("{path}/close"), json!({})).await?;
    for order in &orders[..2] {
        let path = format!("/v1/orders/{}", text(order));
        let packed = json!({ "step": "packing" });
        operator.post(&format!("{path}/steps"), packed).await?;
        operator.post(&format!("{path}/issue"), json!({})).await?;
    }
    Ok(company.logins(name))
}
