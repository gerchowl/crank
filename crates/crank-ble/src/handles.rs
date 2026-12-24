//! The peripheral handle a connect goes through (ADR-0002 §6, #817).
//!
//! btleplug 0.13 on `CoreBluetooth` (macOS) keeps a peripheral's handle in its adapter after
//! the link drops (on a disconnect or a radio power-off), but the notification channel behind
//! that handle died with the link. When the peripheral is discovered again, the new channel
//! goes nowhere, because the adapter already lists that id (deviceplug/btleplug#413). A connect
//! through the listed handle then connects, discovers and takes writes, which go by UUID, and
//! never delivers a notification: the FE-C connect times out on page 54 and the strap shows no
//! heart rate. So a connect never uses the listed handle as it is. It retrieves the
//! peripheral by its identifier, and the central builds a handle with a live channel
//! ([`live`]).
//!
//! The central is not cleared first: btleplug's `clear_peripherals` cancels every connection
//! the central holds, so a trainer's reconnect would drop a connected strap (and the other way
//! round). The HIL tool holds a single peripheral, so it does clear (`hil_fec` session).
//!
//! Left open (#832): when a scan rediscovers the peripheral after the drop but before this
//! retrieve, btleplug 0.13 drops the rediscovered channel and the retrieve then gives no handle.
//! The reconnect fails `NotFound` and keeps retrying on its backoff, and it never falls back
//! to the stale handle.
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
    /// The handle the central lists for `dev`, if it lists one. After a drop this may be the
    /// handle held from before it, whose notifications are dead.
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

/// The handle a connect to `dev` goes through: the one retrieved by identifier for the handle
/// the central lists, never the listed one itself. Every connect of the trainer and the strap,
/// reconnect attempts included, looks its peripheral up here (ADR-0002 §6, #817).
///
/// Why: btleplug 0.13 on `CoreBluetooth` keeps a peripheral's handle after its link drops, but
/// the notification channel behind it died with the link, and a rediscovery's new channel goes
/// nowhere (deviceplug/btleplug#413). A connect through that handle connects and takes writes,
/// and never delivers a notification. A retrieve by identifier makes the central build a handle
/// with a live channel. The central is not cleared first, because `clear_peripherals` cancels
/// every link it holds, the other device's included. If a scan rediscovered the peripheral
/// before this retrieve, btleplug gives no handle (#832): the caller gets `NotFound` and retries.
///
/// # Errors
///
/// `NotFound` when the central does not list `dev` (a scan has to find it first) or does not
/// give a live handle for it yet; the central's own errors otherwise. The caller retries: a
/// reconnect on its backoff (ADR-0002 §6).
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
