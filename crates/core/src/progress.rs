/// Progress reporting shared by the CLI (terminal bars) and the app (events).
/// Implementations must be cheap: `inc` is called once per file.
pub trait Progress: Send + Sync {
    /// A new phase starts. `total` is `None` when unknown (e.g. walking folders).
    fn phase(&self, name: &str, total: Option<u64>);
    fn inc(&self, n: u64);
    fn message(&self, msg: &str);
    fn finish(&self) {}
}

pub struct NoProgress;

impl Progress for NoProgress {
    fn phase(&self, _: &str, _: Option<u64>) {}
    fn inc(&self, _: u64) {}
    fn message(&self, _: &str) {}
}
