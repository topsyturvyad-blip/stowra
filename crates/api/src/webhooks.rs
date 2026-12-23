//! Sends webhooks.
//!
//! Each request is a POST of `{"id", "event", "created_at", "data"}` with the
//! header `Stowra-Signature: t=<unix time>,v1=<hex>`, where the hex part is
//! HMAC-SHA256 of `<unix time>.<body>` with the webhook's secret. Any 2xx
//! answer counts as delivered. The same event may come twice; its `id` stays
//! the same.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::{
    Client, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use serde_json::json;
use sha2::Sha256;
use stowra_db::{Db, DbError, Outgoing};
use stowra_domain::Error;

const AT_ONCE: i64 = 200;

/// The address of a webhook is chosen by a customer, so it must not lead into
/// our own network. `private` allows that, for tests and local work only.
pub(crate) fn check_url(url: &str, private: bool) -> Result<(), Error> {
    let refuse = |problem| Err(Error::NotPossible { problem });
    let Ok(url) = Url::parse(url) else {
        return refuse("this is not a web address");
    };
    if private {
        return Ok(());
    }
    if url.scheme() != "https" {
        return refuse("a webhook needs an https address");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return refuse("no user name or password in the address, please");
    }
    // Names are checked when they are looked up, see `PublicOnly`.
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.parse::<IpAddr>().is_ok_and(|ip| !is_public(ip)) {
        return refuse("this address is not public");
    }
    Ok(())
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (b == 18 || b == 19)))
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            // Global addresses only, without documentation and the tunnels
            // that can carry a private IPv4 address.
            (0x2000..0x4000).contains(&a) && a != 0x2002 && !(a == 0x2001 && (b == 0 || b == 0xdb8))
        }
    }
}

/// Looks names up, but gives out public addresses only. The connection uses
/// exactly these, so a name cannot change between check and use.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let public: Vec<SocketAddr> = found.filter(|a| is_public(a.ip())).collect();
            if public.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

fn client(private: bool) -> reqwest::Result<Client> {
    let mut client = Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(Policy::none())
        .no_proxy()
        .user_agent("Stowra");
    if !private {
        client = client.https_only(true).dns_resolver(Arc::new(PublicOnly));
    }
    client.build()
}

pub(crate) fn signature(secret: &str, time: i64, body: &str) -> String {
    // HMAC takes keys of any length.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return String::new();
    };
    mac.update(format!("{time}.{body}").as_bytes());
    let bytes = mac.finalize().into_bytes();
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("t={time},v1={hex}")
}

async fn send(client: &Client, event: &Outgoing) -> Result<(), String> {
    let body = json!({
        "id": event.id,
        "event": event.event,
        "created_at": event.created_at,
        "data": event.data,
    })
    .to_string();
    let signature = signature(&event.secret, Utc::now().timestamp(), &body);
    let answer = client
        .post(&event.url)
        .header("Content-Type", "application/json")
        .header("Stowra-Signature", signature)
        .body(body)
        .send()
        .await
        // Without the address: it may hold a token, and this text is stored.
        .map_err(|error| error.without_url().to_string())?;
    if answer.status().is_success() {
        Ok(())
    } else {
        Err(format!("answered {}", answer.status()))
    }
}

/// Sends what is due now; returns how many events that were.
pub async fn send_due(db: &Db, private: bool) -> Result<usize, DbError> {
    let client = client(private).map_err(|error| {
        let error = std::io::Error::other(error);
        DbError::Sqlx(error.into())
    })?;
    let events = db.take_outgoing(AT_ONCE).await?;
    let count = events.len();
    let mut sending = tokio::task::JoinSet::new();
    for event in events {
        let (db, client) = (db.clone(), client.clone());
        sending.spawn(async move {
            let error = send(&client, &event).await.err();
            db.sent(&event, error.as_deref()).await
        });
    }
    while let Some(done) = sending.join_next().await {
        if let Ok(result) = done {
            result?;
        }
    }
    Ok(count)
}

/// Runs for as long as the server does.
pub async fn send_forever(db: Db, private: bool) {
    let mut cleaned: Option<Instant> = None;
    loop {
        if cleaned.is_none_or(|at| at.elapsed() > Duration::from_secs(3600)) {
            cleaned = Some(Instant::now());
            if let Err(error) = db.forget_old_events().await {
                eprintln!("webhooks: {error}");
            }
        }
        match send_due(&db, private).await {
            Ok(1..) => continue,
            Ok(0) => {}
            Err(error) => eprintln!("webhooks: {error}"),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhooks_do_not_reach_inside() {
        for good in ["https://example.com/hook", "https://93.184.215.14:8443/"] {
            assert_eq!(check_url(good, false), Ok(()), "{good}");
        }
        for bad in [
            "http://example.com/hook",
            "https://127.0.0.1/",
            "https://2130706433/", // 127.0.0.1 as one number
            "https://10.1.2.3/",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/",
            "https://[::1]/",
            "https://[::ffff:10.0.0.1]/",
            "https://[fd00::1]/",
            "https://user:pass@example.com/",
            "example.com",
            "file:///etc/passwd",
        ] {
            assert!(check_url(bad, false).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_name_that_points_inside_is_refused() {
        let client = client(false).unwrap();
        let error = client.get("https://localhost/").send().await.unwrap_err();
        assert!(format!("{error:?}").contains("no public address"));
    }

    #[test]
    fn signature_is_the_documented_one() {
        // echo -n '1700000000.{}' | openssl dgst -sha256 -hmac key
        assert_eq!(signature("key", 1_700_000_000, "{}"), SIGNED);
    }

    const SIGNED: &str =
        "t=1700000000,v1=9d713ed406bb7076d4123f0dc2c39d2df5c654ed4b0cd56b52c8b4c940bd63ae";
}
