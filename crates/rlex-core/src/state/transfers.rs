use crate::p2p::{
    Engine, TransferInfo,
    cache::{Cache, GB},
};
use crate::store::Store;
use anyhow::anyhow;
use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use std::path::PathBuf;
use std::sync::Arc;

/// The engine starting up, shared by everything waiting on it.
pub type EngineStart = Shared<BoxFuture<'static, Result<Arc<Engine>, String>>>;

pub enum EngineStatus {
    /// Not needed yet: it starts when a P2P stream first plays, or with the app
    /// when there are transfers to resume.
    Off,
    Starting(EngineStart),
    Ready(Arc<Engine>),
    Failed(String),
}

pub struct P2pService {
    store: Store,
    engine: EngineStatus,
    cache: Arc<Cache>,
}

impl P2pService {
    pub fn new(store: &Store) -> Self {
        Self {
            store: store.clone(),
            engine: EngineStatus::Off,
            cache: Cache::new(store.root().join("stream-cache"), 10 * GB),
        }
    }

    pub fn cache(&self) -> Option<&Arc<Cache>> {
        (!self.store.is_read_only()).then_some(&self.cache)
    }

    pub fn status(&self) -> &EngineStatus {
        &self.engine
    }

    pub fn has_saved_transfers(&self) -> bool {
        crate::p2p::has_saved_transfers(self.store.root())
    }

    /// Has every P2P stream wait for ever, as with an engine that never answers.
    #[cfg(any(test, feature = "test-support"))]
    pub fn stall_engine(&mut self) {
        self.engine = EngineStatus::Starting(futures::future::pending().boxed().shared());
    }

    /// The P2P engine's start, beginning it if it isn't running; `true`
    /// with a start that just began, for the caller to follow. After a
    /// failed start, the next call tries again.
    pub fn start_engine(&mut self, dir: PathBuf) -> (EngineStart, bool) {
        match &self.engine {
            EngineStatus::Starting(start) => return (start.clone(), false),
            EngineStatus::Ready(engine) => {
                return (
                    futures::future::ready(Ok(engine.clone())).boxed().shared(),
                    false,
                );
            }
            EngineStatus::Off | EngineStatus::Failed(_) => {}
        }
        if self.store.is_read_only() {
            let blocked = futures::future::ready(Err("P2P is disabled in previews".into()));
            return (blocked.boxed().shared(), false);
        }
        let root = self.store.root().to_owned();
        let start = async move {
            // Spawned so the session lives on the runtime, whoever polls this.
            crate::runtime::get()
                .spawn(Engine::start(dir, root))
                .await
                .map_err(|err| err.to_string())
                .and_then(|result| result.map_err(|err| format!("{err:#}")))
        }
        .boxed()
        .shared();
        self.engine = EngineStatus::Starting(start.clone());
        (start, true)
    }

    pub fn engine_started(&mut self, result: &Result<Arc<Engine>, String>) {
        self.engine = match result {
            Ok(engine) => EngineStatus::Ready(engine.clone()),
            Err(err) => EngineStatus::Failed(err.clone()),
        };
    }

    /// Empty unless the engine is running.
    pub fn transfers(&self) -> Vec<TransferInfo> {
        match &self.engine {
            EngineStatus::Ready(engine) => engine.transfers(),
            _ => Vec::new(),
        }
    }

    pub fn ready_engine(&self) -> anyhow::Result<Arc<Engine>> {
        match &self.engine {
            EngineStatus::Ready(engine) => Ok(engine.clone()),
            _ => Err(anyhow!("The P2P engine isn't running")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_cannot_open_cache_or_start_transfers() {
        let store = Store::temporary().read_only();
        let mut service = P2pService::new(&store);
        assert!(service.cache().is_none());
        let (request, began) = service.start_engine(store.root().to_owned());
        assert!(!began);
        assert!(request.now_or_never().unwrap().is_err());
        assert!(matches!(service.status(), EngineStatus::Off));
    }

    #[test]
    fn starts_once_and_retries_after_failure() {
        let store = Store::temporary();
        let mut service = P2pService::new(&store);
        let dir = store.root().join("downloads");
        let (first, began) = service.start_engine(dir.clone());
        assert!(began);
        let (second, began) = service.start_engine(dir.clone());
        assert!(!began);
        assert!(first.ptr_eq(&second));
        service.engine_started(&Err("offline".into()));
        let (retry, began) = service.start_engine(dir);
        assert!(began);
        assert!(!retry.ptr_eq(&first));
    }
}
