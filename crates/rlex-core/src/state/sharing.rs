use crate::library::Library;
use crate::server::{Event, Server};
use crate::sharing::Sharing;
use crate::store::Store;
use anyhow::anyhow;

pub struct Serving {
    pub server: Server,
    /// Where others find this computer.
    pub address: String,
    pub tailscale: Option<String>,
}

pub struct SharingService {
    store: Store,
    pub config: Sharing,
    serving: Option<Serving>,
}

impl SharingService {
    pub fn load(store: &Store) -> Self {
        Self {
            config: store.load(Sharing::FILE),
            store: store.clone(),
            serving: None,
        }
    }

    pub fn start(&mut self, tell: impl Fn(Event) + Send + Sync + 'static) -> anyhow::Result<()> {
        self.stop();
        let server = Server::start(
            self.config.port,
            self.config.name.clone(),
            self.config.devices.clone(),
            self.store.root().join(Library::FILE),
            tell,
        )?;
        let addresses = crate::server::addresses();
        let address = addresses.first().cloned().unwrap_or_default();
        self.serving = Some(Serving {
            server,
            tailscale: crate::sharing::tailscale_address(&addresses).filter(|a| *a != address),
            address,
        });
        Ok(())
    }

    pub fn stop(&mut self) {
        self.serving = None;
    }

    pub fn serving(&self) -> Option<&Serving> {
        self.serving.as_ref()
    }

    pub fn save_sharing(&self) -> anyhow::Result<()> {
        self.store
            .save(Sharing::FILE, &self.config)
            .map_err(|err| anyhow!("Couldn't save who may watch from here: {err:#}"))
    }
}
