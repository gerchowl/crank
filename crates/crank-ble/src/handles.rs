//! The peripheral handle a connect goes through (ADR-0002 §6, #817, #832).
//!
//! btleplug 0.13.5 on `CoreBluetooth` (macOS) keeps three records of a peripheral: the
//! `CoreBluetooth` thread's entry, which holds the sender of one notification channel
//! (`corebluetooth/internal.rs`), and the adapter's handles and its `AdapterManager` listing
//! (`corebluetooth/adapter.rs`, `common/adapter_manager.rs`). When the link drops (a disconnect
//! or a radio power-off) all three let go of the peripheral: the entry is removed, and
//! `DeviceDisconnected` removes the id from the handles and from the listing
//! (`AdapterManager::emit`). A `Peripheral` the app still holds from before the drop reads a
//! channel nobody sends on any more: a connect through it connects and takes writes, which go
//! by UUID, and never delivers a notification (deviceplug/btleplug#413, the HIL tool before
//! #816). A rediscovery or a retrieve builds a new entry and a new handle over a live channel,
//! and lists it.
//!
//! So a connect never goes through a handle held from before: every connect, reconnect attempts
//! included, looks the peripheral up again ([`live`]). The lookup takes the listed handle's id and
//! retrieves it by that identifier: the adapter gives back the handle it holds for the id (the
//! one it lists), and `CoreBluetooth` refreshes the native peripheral object behind the entry.
//!
//! The central is not cleared first: btleplug's `clear_peripherals` cancels every connection
//! the central holds, so a trainer's reconnect would drop a connected strap (and the other way
//! round). The HIL tool holds a single peripheral, so it does clear (`hil_fec` session).
//!
//! #832 assumed that the listing keeps a dropped id, so that a scan's rediscovery would be
//! dropped and a later retrieve would give nothing. btleplug 0.13.5 removes the id on the drop, so
//! that state is not reached; the model tests drive it through every sequence that was thought to
//! reach it (`tests/btleplug_model.rs`).
use btleplug::{
    api::{Central as _, Peripheral as _, RetrievePeripheralsOptions},
    platform::{Adapter, Peripheral},
};
use crank_devices::{DeviceError, DeviceRef};
use futures_util::future::BoxFuture;

/// The peripheral handles a central gives out (btleplug's [`Adapter`]), as a connect needs them.
pub trait Handles: Send + Sync {
    /// One peripheral's handle (btleplug's [`Peripheral`]).
    type Handle: Send + 'static;
    /// The handle the central lists for `dev`, if it lists one: after a drop, only once a scan
    /// has rediscovered it.
    fn listed(
        &self,
        dev: &DeviceRef,
    ) -> BoxFuture<'static, Result<Option<Self::Handle>, DeviceError>>;
    /// The central's live handle for the peripheral `listed` names, retrieved by its
    /// identifier; `None` while the host does not give one.
    fn retrieve(
        &self,
        listed: &Self::Handle,
    ) -> BoxFuture<'static, Result<Option<Self::Handle>, DeviceError>>;
}

/// The handle a connect to `dev` goes through: looked up again on every connect of the trainer
/// and the strap, reconnect attempts included, and retrieved by the identifier of the handle the
/// central lists (ADR-0002 §6, #817).
///
/// Why: a `Peripheral` held from before a drop reads a channel that died with the link
/// (deviceplug/btleplug#413): a connect through it connects and takes writes, and never delivers
/// a notification. btleplug 0.13 unlists a dropped peripheral, and a rediscovery or a retrieve
/// builds a handle with a live channel; the retrieve also makes `CoreBluetooth` refresh its
/// native object for the peripheral. The central is not cleared first, because
/// `clear_peripherals` cancels every link it holds, the other device's included.
///
/// # Errors
///
/// `NotFound` when the central does not list `dev` (a scan has to find it first) or does not
/// give a handle for it (the radio is off or resetting); the central's own errors otherwise. The
/// caller retries: a reconnect on its backoff (ADR-0002 §6).
pub async fn live<H: Handles>(central: &H, dev: &DeviceRef) -> Result<H::Handle, DeviceError> {
    let listed = central.listed(dev).await?.ok_or(DeviceError::NotFound)?;
    central
        .retrieve(&listed)
        .await?
        .ok_or(DeviceError::NotFound)
}

impl Handles for Adapter {
    type Handle = Peripheral;
    fn listed(
        &self,
        dev: &DeviceRef,
    ) -> BoxFuture<'static, Result<Option<Peripheral>, DeviceError>> {
        let (adapter, dev) = (self.clone(), dev.clone());
        Box::pin(async move {
            Ok(adapter
                .peripherals()
                .await
                .map_err(crate::gatt::gatt)?
                .into_iter()
                .find(|p| p.id().to_string() == dev.0))
        })
    }
    fn retrieve(
        &self,
        listed: &Peripheral,
    ) -> BoxFuture<'static, Result<Option<Peripheral>, DeviceError>> {
        let (adapter, id) = (self.clone(), listed.id());
        Box::pin(async move {
            let options = RetrievePeripheralsOptions {
                identifiers: Some(vec![id.clone()]),
                services: None,
            };
            Ok(adapter
                .retrieve_peripherals(options)
                .await
                .map_err(crate::gatt::gatt)?
                .into_iter()
                .find(|p| p.id() == id))
        })
    }
}
