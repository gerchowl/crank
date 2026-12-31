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
//! The listing alone can fall out of step with the other two records (#832). An app's
//! `disconnect()` that the thread answers `Ok` emits a `DeviceDisconnected` of its own, from the
//! app's task, after the answer (`corebluetooth/peripheral.rs`, `disconnect`). The thread answers
//! `Ok` at once when it has no entry for the id (`internal.rs`, `disconnect_peripheral`), which
//! is the case for the handle a driver disconnects after its link dropped. A scan whose
//! `didDiscoverPeripheral` lands between that answer and the emit builds a new entry and a new
//! listed handle, and the emit then unlists that handle while the entry and the adapter's
//! handles keep it. Its later sightings come as `ServicesAdvertisement` events from the handle's
//! own task (the adapter ignores `DeviceUpdated` for an unlisted id), and a lookup by the
//! listing finds nothing: until a power cycle, every connect would fail `NotFound`. (On a live
//! link the thread drains the app's future with an error, `confirm_disconnect`, so the app emits
//! nothing.) So a scan's sighting goes through [`sighted`]: an id the central does not list is
//! retrieved by that id, which gives the handle the adapter holds for it and lists it again.
//! The retrieve is never made for an id no scan has just reported: `CoreBluetooth` gives a
//! known peripheral by its identifier even out of range, and a connect to it would not end.
//!
//! The central is not cleared first: btleplug's `clear_peripherals` cancels every connection
//! the central holds, so a trainer's reconnect would drop a connected strap (and the other way
//! round). The HIL tool holds a single peripheral, so it does clear (`hil_fec` session).
//!
//! The model tests (`tests/btleplug_model.rs`) keep btleplug's three records as its source does
//! and drive these sequences through the production connect path.
use btleplug::{
    api::{Central as _, Peripheral as _, RetrievePeripheralsOptions},
    platform::{Adapter, Peripheral, PeripheralId},
};
use crank_devices::{DeviceError, DeviceRef};
use futures_util::future::BoxFuture;

/// The peripheral handles a central gives out (btleplug's [`Adapter`]), as a connect needs them.
pub trait Handles: Send + Sync {
    /// One peripheral's handle (btleplug's [`Peripheral`]).
    type Handle: Send + 'static;
    /// A peripheral's identifier (btleplug's [`PeripheralId`]), as a handle and a scan's event
    /// carry it; its text is the [`DeviceRef`].
    type Id: std::fmt::Display + Send + Sync + 'static;
    /// The handle the central lists for `dev`, if it lists one: after a drop, only once a scan
    /// has rediscovered it.
    fn listed(
        &self,
        dev: &DeviceRef,
    ) -> BoxFuture<'static, Result<Option<Self::Handle>, DeviceError>>;
    /// The identifier of `handle`.
    fn id(handle: &Self::Handle) -> Self::Id;
    /// The central's live handle for the peripheral `id` names, retrieved by that identifier;
    /// `None` while the host does not give one.
    fn retrieve(
        &self,
        id: &Self::Id,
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
        .retrieve(&H::id(&listed))
        .await?
        .ok_or(DeviceError::NotFound)
}

/// The handle for a peripheral a running scan has just reported by `id`: the one the central
/// lists, else the one it holds for the id, retrieved by it, which lists it again (#832).
///
/// Why: a disconnect the `CoreBluetooth` thread answers `Ok` for want of an entry unlists the id
/// from the app's task after the answer, also when a rediscovery has built and listed a new
/// handle in between; the adapter keeps that handle and the scan keeps reporting it, but a lookup
/// by the listing never finds it (module docs). Only a sighting retrieves an unlisted id, so the
/// peripheral is in range: a retrieve by identifier alone also gives one that is not.
///
/// # Errors
///
/// The central's.
pub(crate) async fn sighted<H: Handles>(
    central: &H,
    id: &H::Id,
) -> Result<Option<H::Handle>, DeviceError> {
    match central.listed(&DeviceRef(id.to_string())).await? {
        Some(listed) => Ok(Some(listed)),
        None => central.retrieve(id).await,
    }
}

impl Handles for Adapter {
    type Handle = Peripheral;
    type Id = PeripheralId;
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
    fn id(handle: &Peripheral) -> PeripheralId {
        handle.id()
    }
    fn retrieve(
        &self,
        id: &PeripheralId,
    ) -> BoxFuture<'static, Result<Option<Peripheral>, DeviceError>> {
        let (adapter, id) = (self.clone(), id.clone());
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
