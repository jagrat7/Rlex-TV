use crate::library::Library;
use crate::server::{Event, Server};
use crate::sharing::{Device, Sharing};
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
    config: Sharing,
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

    pub fn config(&self) -> &Sharing {
        &self.config
    }

    pub fn set_enabled(&mut self, on: bool) -> anyhow::Result<()> {
        let was = std::mem::replace(&mut self.config.on, on);
        if let Err(err) = self.save_sharing() {
            self.config.on = was;
            return Err(err);
        }
        Ok(())
    }

    pub fn allow_device(&mut self, device: Device) -> anyhow::Result<()> {
        self.config.devices.push(device);
        self.save_sharing()
    }

    pub fn remove_device(&mut self, token: &str) -> anyhow::Result<()> {
        self.config.devices.retain(|d| d.token != token);
        self.save_sharing()
    }

    fn save_sharing(&self) -> anyhow::Result<()> {
        self.store
            .save(Sharing::FILE, &self.config)
            .map_err(|err| anyhow!("Couldn't save who may watch from here: {err:#}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_survive_reopen_without_starting_a_server() {
        let store = Store::temporary();
        let mut sharing = SharingService::load(&store);
        sharing.set_enabled(true).unwrap();
        sharing
            .allow_device(Device {
                name: "Study".into(),
                token: "token".into(),
            })
            .unwrap();
        let mut reopened = SharingService::load(&store);
        assert!(reopened.config().on);
        assert!(reopened.serving().is_none());
        assert_eq!(reopened.config().devices[0].name, "Study");
        reopened.remove_device("token").unwrap();
        assert!(SharingService::load(&store).config().devices.is_empty());
    }
}
