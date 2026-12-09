//! Splitters kept in someone's browser, for using Splitter without an account.
//!
//! The browser keeps the whole splitter (the `state` it was last given, minus the
//! summary) and sends it along with each change: [`run`] loads it into a throwaway
//! database in memory, applies the change with the same handlers as shared splitters
//! use, and answers with the new state, summary included. Nothing is stored here.
//!
//! [`import`] moves such a splitter into the signed-in account.

use axum::body::{Body, to_bytes};
use axum::http::Method;
use tower::ServiceExt;

use super::*;

/// Who works on a splitter kept in a browser; never a real account.
const GUEST_EMAIL: &str = "guest@splitter.invalid";

pub fn guest() -> User {
    User { id: 0, email: GUEST_EMAIL.into(), name: "You".into(), picture: None }
}

// Keep the work for one request small: the settle-up computation grows quickly with
// the number of people. Shared splitters have no such limits.
const MAX_PERSONS: usize = 50;
const MAX_SETS: usize = 50;
const MAX_RATES: usize = 100;
const MAX_BILLS: usize = 2000;

#[derive(Deserialize)]
pub struct Snapshot {
    name: String,
    base_currency: String,
    #[serde(default)]
    persons: Vec<SnapPerson>,
    #[serde(default)]
    groups: Vec<SnapSet>,
    #[serde(default)]
    methods: Vec<SnapSet>,
    #[serde(default)]
    rates: Vec<SnapRate>,
    #[serde(default)]
    bills: Vec<SnapBill>,
}

#[derive(Deserialize)]
struct SnapPerson {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
struct SnapSet {
    id: i64,
    name: String,
    #[serde(default)]
    member_ids: Vec<i64>,
}

#[derive(Deserialize)]
struct SnapRate {
    code: String,
    rate: f64,
}

#[derive(Deserialize)]
struct SnapBill {
    id: i64,
    #[serde(default)]
    rev: i64,
    description: String,
    currency: String,
    date: Option<String>,
    split_mode: String,
    payers: Vec<SnapPayer>,
    shares: Vec<SnapShare>,
}

#[derive(Deserialize)]
struct SnapPayer {
    person_id: i64,
    amount: i64,
}

#[derive(Deserialize)]
struct SnapShare {
    person_id: i64,
    #[serde(default)]
    weight: f64,
    #[serde(default)]
    owed: i64,
}

/// Store `snap` as a new splitter, checking it like any other input (the amounts each
/// person owes are worked out again). `keep_ids`: keep the ids the browser knows them
/// by (in a fresh database); otherwise new ones are given out. Returns the splitter's id.
fn load(conn: &mut Connection, snap: Snapshot, keep_ids: bool) -> ApiResult<i64> {
    if snap.persons.len() > MAX_PERSONS {
        return Err(bad(format!("A splitter in your browser can have at most {MAX_PERSONS} people; sign in for more")));
    }
    if snap.groups.len() > MAX_SETS || snap.methods.len() > MAX_SETS {
        return Err(bad(format!("At most {MAX_SETS} groups and {MAX_SETS} payment methods")));
    }
    if snap.rates.len() > MAX_RATES {
        return Err(bad(format!("At most {MAX_RATES} exchange rates")));
    }
    if snap.bills.len() > MAX_BILLS {
        return Err(bad(format!("A splitter in your browser can have at most {MAX_BILLS} bills; sign in for more")));
    }
    let name = clean_name(&snap.name, "Splitter name")?;
    let base = currency_code(&snap.base_currency)?;
    let id = |old: i64| keep_ids.then_some(old);

    let tx = conn.transaction()?;
    tx.execute("INSERT INTO splitters (name, base_currency) VALUES (?1, ?2)", params![name, base])?;
    let sid = tx.last_insert_rowid();

    let mut persons: HashMap<i64, i64> = HashMap::new();
    for p in &snap.persons {
        let name = clean_name(&p.name, "Name")?;
        tx.execute("INSERT INTO persons (id, splitter_id, name) VALUES (?1, ?2, ?3)", params![id(p.id), sid, name])?;
        if persons.insert(p.id, tx.last_insert_rowid()).is_some() {
            return Err(bad(format!("Person {} appears twice", p.id)));
        }
    }
    let person = |old: i64| persons.get(&old).copied().ok_or_else(|| bad(format!("Unknown person {old}")));

    for (t, sets) in [(&GROUPS, &snap.groups), (&METHODS, &snap.methods)] {
        for set in sets {
            let name = clean_name(&set.name, t.what)?;
            tx.execute(
                &format!("INSERT INTO {} (id, splitter_id, name) VALUES (?1, ?2, ?3)", t.table),
                params![id(set.id), sid, name],
            )?;
            let set_id = tx.last_insert_rowid();
            let members = set.member_ids.iter().map(|&p| person(p)).collect::<ApiResult<BTreeSet<i64>>>()?;
            for m in members {
                tx.execute(
                    &format!("INSERT INTO {} ({}, person_id) VALUES (?1, ?2)", t.members, t.fk),
                    params![set_id, m],
                )?;
            }
        }
    }

    for r in &snap.rates {
        let code = currency_code(&r.code)?;
        if !(r.rate.is_finite() && r.rate > 0.0) {
            return Err(bad("Rate must be a positive number"));
        }
        if code != base {
            tx.execute("INSERT INTO rates (splitter_id, code, rate) VALUES (?1, ?2, ?3)", params![sid, code, r.rate])?;
        }
    }

    let mut bills: Vec<&SnapBill> = snap.bills.iter().collect();
    bills.sort_by_key(|b| b.id);
    for b in bills {
        if b.date.as_ref().is_some_and(|d| d.chars().count() > 32) {
            return Err(bad("Bill date is too long"));
        }
        let input = BillInput {
            description: b.description.clone(),
            currency: b.currency.clone(),
            date: b.date.clone(),
            payers: b
                .payers
                .iter()
                .map(|p| Ok(PayerInput { person_id: person(p.person_id)?, amount: p.amount }))
                .collect::<ApiResult<_>>()?,
            split_mode: b.split_mode.clone(),
            shares: b
                .shares
                .iter()
                .map(|s| {
                    let value = match b.split_mode.as_str() {
                        "exact" => s.owed as f64,
                        "shares" => s.weight,
                        _ => 1.0,
                    };
                    Ok(ShareInput { person_id: person(s.person_id)?, value })
                })
                .collect::<ApiResult<_>>()?,
            rev: None,
        };
        let p = prepare_bill(input)?;
        tx.execute(
            "INSERT INTO bills (id, splitter_id, description, currency, date, split_mode, rev)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id(b.id), sid, p.description, p.currency, p.date, p.split_mode, b.rev.max(0)],
        )?;
        let bill_id = tx.last_insert_rowid();
        for (person_id, amount) in &p.payers {
            tx.execute(
                "INSERT INTO bill_payers (bill_id, person_id, amount) VALUES (?1, ?2, ?3)",
                params![bill_id, person_id, amount],
            )?;
        }
        for (person_id, weight, owed) in &p.shares {
            tx.execute(
                "INSERT INTO bill_shares (bill_id, person_id, weight, owed) VALUES (?1, ?2, ?3, ?4)",
                params![bill_id, person_id, weight, owed],
            )?;
        }
    }
    tx.commit()?;
    Ok(sid)
}

#[derive(Deserialize)]
pub struct LocalRequest {
    splitter: Snapshot,
    /// The change, as it would be sent for a shared splitter: e.g. `POST` `/bills` with
    /// the bill. `GET` with no path only computes the state.
    method: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    body: Option<serde_json::Value>,
}

/// Only a splitter's contents can be changed here (not sharing or deleting it), and the
/// path is plain: `/bills/3`, `/rates/EUR`.
fn content_path(method: &str, path: &str) -> ApiResult<Method> {
    let method = match method {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "DELETE" => Method::DELETE,
        _ => return Err(bad("Unknown method")),
    };
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    let plain = path.is_empty()
        || (path.starts_with('/')
            && path.len() <= 64
            && segments.iter().all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric())));
    let content = matches!(
        segments.first().copied(),
        None | Some("settings" | "name" | "persons" | "groups" | "methods" | "rates" | "bills")
    );
    if !plain || !content || (path.is_empty() && method != Method::GET) {
        return Err(bad("Not something a splitter in your browser can do"));
    }
    Ok(method)
}

async fn call(app: &Router, method: Method, uri: String, body: Option<&serde_json::Value>) -> (StatusCode, serde_json::Value) {
    let body = body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty);
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .expect("request");
    let res = app.clone().oneshot(req).await.expect("infallible");
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 16 << 20).await.unwrap_or_default();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

/// Apply one change to a splitter kept in the browser; answers
/// `{ data, state }`: what the change answered, and the splitter afterwards.
pub async fn run(State(st): State<AppState>, Json(req): Json<LocalRequest>) -> ApiResult<Response> {
    let method = content_path(&req.method, &req.path)?;
    let mut conn = crate::db::open_memory()?;
    let sid = load(&mut conn, req.splitter, true)?;
    conn.execute(
        "INSERT INTO members (splitter_id, email, role) VALUES (?1, ?2, 'owner')",
        params![sid, GUEST_EMAIL],
    )?;
    let state = AppState {
        db: Arc::new(Mutex::new(conn)),
        attempts: Arc::default(),
        auth: st.guest.clone(),
        guest: st.guest.clone(),
    };
    let app = Router::new().nest("/s/{sid}", content_routes()).with_state(state);

    let mut data = serde_json::Value::Null;
    if !(method == Method::GET && req.path.is_empty()) {
        let (status, answer) = call(&app, method, format!("/s/{sid}{}", req.path), req.body.as_ref()).await;
        if !status.is_success() {
            return Ok((status, Json(answer)).into_response());
        }
        data = answer;
    }
    let (status, state) = call(&app, Method::GET, format!("/s/{sid}"), None).await;
    if !status.is_success() {
        eprintln!("local splitter: reading the state answered {status}");
        return Err(AppError(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong".into()));
    }
    Ok(Json(json!({ "data": data, "state": state })).into_response())
}

#[derive(Deserialize)]
pub struct ImportRequest {
    splitter: Snapshot,
}

/// Move a splitter from the browser into the signed-in account.
pub async fn import(
    State(st): State<AppState>,
    user: User,
    Json(req): Json<ImportRequest>,
) -> ApiResult<Json<IdResponse>> {
    let mut conn = st.db();
    let id = load(&mut conn, req.splitter, false)?;
    conn.execute(
        "INSERT INTO members (splitter_id, email, role, name) VALUES (?1, ?2, 'owner', ?3)",
        params![id, user.email, user.name],
    )?;
    Ok(Json(IdResponse { id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        serde_json::from_value(json!({
            "name": "Lisbon", "base_currency": "EUR",
            "persons": [{ "id": 4, "name": "Ann" }, { "id": 9, "name": "Ben" }],
            "groups": [{ "id": 2, "name": "All", "member_ids": [4, 9] }],
            "methods": [{ "id": 3, "name": "MobilePay", "member_ids": [4, 9] }],
            "rates": [{ "code": "DKK", "rate": 0.134 }],
            "bills": [
                { "id": 7, "rev": 2, "description": "Dinner", "currency": "EUR", "date": "2026-12-01", "split_mode": "equal",
                  "payers": [{ "person_id": 4, "amount": 1001 }],
                  "shares": [{ "person_id": 4, "weight": 1, "owed": 0 }, { "person_id": 9, "weight": 1, "owed": 0 }] },
                { "id": 8, "description": "Taxi", "currency": "DKK", "date": null, "split_mode": "exact",
                  "payers": [{ "person_id": 9, "amount": 500 }],
                  "shares": [{ "person_id": 4, "weight": 500, "owed": 500 }] }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn loads_keeping_or_renumbering_ids() {
        let mut conn = crate::db::open_memory().unwrap();
        let sid = load(&mut conn, snapshot(), true).unwrap();
        let owed: Vec<(i64, i64)> = conn
            .prepare("SELECT person_id, owed FROM bill_shares WHERE bill_id = 7 ORDER BY person_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // The amounts owed are worked out again, not taken from the browser.
        assert_eq!(owed, vec![(4, 501), (9, 500)]);
        let rev: i64 = conn.query_row("SELECT rev FROM bills WHERE id = 7", [], |r| r.get(0)).unwrap();
        assert_eq!(rev, 2);

        // Into a database that already has these ids: new ones, same contents.
        let sid2 = load(&mut conn, snapshot(), false).unwrap();
        assert_ne!(sid, sid2);
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM bill_shares s JOIN bills b ON b.id = s.bill_id
                 JOIN persons p ON p.id = s.person_id AND p.splitter_id = b.splitter_id WHERE b.splitter_id = ?1",
                [sid2],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3);
    }

    #[test]
    fn refuses_bad_snapshots() {
        let mut conn = crate::db::open_memory().unwrap();
        let mut s = snapshot();
        s.bills[1].shares[0].person_id = 99;
        assert!(load(&mut conn, s, true).is_err());
        let mut s = snapshot();
        s.persons[1].name = "Ann".into();
        assert!(load(&mut conn, s, true).is_err());
        let mut s = snapshot();
        s.rates[0].rate = -1.0;
        assert!(load(&mut conn, s, true).is_err());
        // Nothing half-loaded is left behind.
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM splitters", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn only_content_paths() {
        assert!(content_path("GET", "").is_ok());
        assert!(content_path("PUT", "/bills/3").is_ok());
        assert!(content_path("PUT", "/rates/EUR").is_ok());
        assert!(content_path("DELETE", "").is_err());
        assert!(content_path("GET", "/invite").is_err());
        assert!(content_path("POST", "/members").is_err());
        assert!(content_path("GET", "/bills/../invite").is_err());
        assert!(content_path("GET", "/bills?x=1").is_err());
        assert!(content_path("PATCH", "/bills").is_err());
    }
}
