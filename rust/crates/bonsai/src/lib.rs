//! bonsai: the read/write contract facade — the only surface a consumer
//! couples to (port plan SS3, SS6). The CLI is a thin shell over this library
//! so `bonsai-watch` and the CLI share operations (e.g. `refresh`).
//!
//! Port slice 5 (port plan SS8). Pre-cutover, the write side carries the
//! safety rail: writes are refused against stores not marked as scratch
//! (port plan SS16).

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
