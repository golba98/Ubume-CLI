//! Day-one gate: the dependencies that compile C code build and link from a path with a space.

#[test]
fn bundled_sqlite_opens_in_memory() {
    let db = rusqlite::Connection::open_in_memory().expect("in-memory database opens");
    let answer: i64 = db
        .query_row("select 40 + 2", [], |row| row.get(0))
        .expect("query runs");
    assert_eq!(answer, 42);
}

#[test]
fn http_client_builds_with_the_ring_provider() {
    ubume_core::http::ensure_tls_provider();
    reqwest::Client::builder()
        .build()
        .expect("client builds with the installed TLS provider");
}
