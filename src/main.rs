mod api;
mod auth;
mod db;
mod settle;

use std::env;

#[tokio::main]
async fn main() {
    let db_path = env::var("SPLITTER_DB").unwrap_or_else(|_| "splitter.db".into());
    let addr = env::var("SPLITTER_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".into());

    let conn = db::open(&db_path).unwrap_or_else(|e| panic!("cannot open database {db_path}: {e}"));

    // `splitter adopt <email>`: give splitters without members (from before accounts) an owner.
    let args: Vec<String> = env::args().skip(1).collect();
    if let [cmd, email] = args.as_slice()
        && cmd == "adopt"
    {
        let n = db::adopt(&conn, email).unwrap_or_else(|e| panic!("cannot adopt splitters: {e}"));
        println!("{email} now owns {n} splitter(s) that had no members.");
        return;
    } else if !args.is_empty() {
        eprintln!("usage: splitter            run the server\n       splitter adopt EMAIL  give splitters without members an owner");
        std::process::exit(2);
    }

    let app = api::router(api::AppState::new(conn, auth::Auth::from_env()));

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .unwrap_or_else(|e| panic!("cannot bind {addr}: {e}"));
    println!("Splitter listening on http://{addr} (database: {db_path})");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        })
        .await
        .unwrap();
}
