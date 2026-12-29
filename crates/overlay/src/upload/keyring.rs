use super::*;
use oo7::Secret;
use oo7::dbus::{Collection, Error, Service, ServiceError};
use oo7::zbus;

const LABEL: &str = "Chroma uploader";
#[cfg(not(test))]
const ATTRIBUTES: [(&str, &str); 2] = [("application", "Chroma"), ("purpose", "uploader")];
#[cfg(test)]
const ATTRIBUTES: [(&str, &str); 2] = [("application", "Chroma-test"), ("purpose", "uploader")];

const NO_ACCESS: &str = "Could not access your keyring. Unlock it and try again.";

/// Whether nothing on this computer stores secrets.
fn is_absent(error: &Error) -> bool {
    let (Error::ZBus(error) | Error::Service(ServiceError::ZBus(error))) = error else {
        return false;
    };
    match error {
        zbus::Error::MethodError(name, ..) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        ),
        zbus::Error::FDO(error) => matches!(
            **error,
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_)
        ),
        zbus::Error::Address(_) | zbus::Error::InputOutput(_) => true,
        _ => false,
    }
}

/// The user's keyring, or nothing if this computer has none.
async fn keyring() -> Result<Option<Collection>, Error> {
    let service = match Service::new().await {
        Err(e) if is_absent(&e) => return Ok(None),
        service => service?,
    };
    service.with_alias(Service::DEFAULT_COLLECTION).await
}

async fn store(secret: Vec<u8>) -> Result<(), Error> {
    let keyring = Service::new().await?.default_collection().await?;
    if keyring.is_locked().await? {
        keyring.unlock(None).await?;
    }
    let secret = Secret::text(String::from_utf8_lossy(&secret));
    keyring
        .create_item(LABEL, &ATTRIBUTES, secret, true, None)
        .await?;
    Ok(())
}

async fn read() -> Result<Option<Secret>, Error> {
    let Some(keyring) = keyring().await? else {
        return Ok(None);
    };
    let items = keyring.search_items(&ATTRIBUTES).await?;
    let Some(item) = items.first() else {
        return Ok(None);
    };
    if item.is_locked().await? {
        item.unlock(None).await?;
    }
    item.secret().await.map(Some)
}

async fn remove() -> Result<(), Error> {
    let Some(keyring) = keyring().await? else {
        return Ok(());
    };
    for item in keyring.search_items(&ATTRIBUTES).await? {
        if item.is_locked().await? {
            item.unlock(None).await?;
        }
        item.delete(None).await?;
    }
    Ok(())
}

pub(super) fn save(bytes: Vec<u8>) -> Result<()> {
    match pollster::block_on(store(bytes)) {
        Err(e) if is_absent(&e) => {
            bail!("This computer has no keyring to save the uploader in.")
        }
        saved => saved.context("Could not save the uploader in your keyring."),
    }
}

pub(super) fn load() -> Result<Option<String>> {
    let Some(secret) = pollster::block_on(read()).context(NO_ACCESS)? else {
        return Ok(None);
    };
    let saved = std::str::from_utf8(secret.as_bytes())
        .map_err(|_| anyhow!("The saved uploader is damaged. Connect it again."))?;
    Ok(Some(saved.to_owned()))
}

pub(super) fn forget() -> Result<()> {
    pollster::block_on(remove()).context("Could not remove the uploader from your keyring.")
}

#[test]
#[ignore = "needs an unlocked keyring"]
fn temporary_test_uploader_round_trips_and_is_forgotten() {
    assert!(load().unwrap().is_none());
    save(b"first-synthetic-test-only".to_vec()).unwrap();
    save(b"synthetic-test-only".to_vec()).unwrap();
    let loaded = load();
    forget().unwrap();
    assert_eq!(loaded.unwrap().unwrap(), "synthetic-test-only");
    assert!(load().unwrap().is_none());
}
