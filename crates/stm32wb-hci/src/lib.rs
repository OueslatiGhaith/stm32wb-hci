//! Bluetooth HCI commands and events for the STM32WB wireless coprocessor
//! and the STM32WBA BLE stack.
//!
//! Every declaration is checked at compile time against a catalog extracted
//! from ST's STM32CubeWB sources, for the wireless binary the features
//! select: exactly one `fw_*` feature, the STM32CubeWB release, and optionally
//! one `stack-*` feature, the BLE stack profile. Omitting `stack-*` compiles
//! only `shci` and `wire`, for non-BLE coprocessor binaries such as standalone
//! 802.15.4, Thread, or Zigbee. A command or event that the selected binary
//! does not implement is not compiled.
//!
//! The STM32WBA BLE stack library is selected the same way, by one `wba_*`
//! feature, the STM32CubeWBA release, and one `stack-wba-*` feature, its
//! profile, and checked against a catalog extracted from ST's STM32CubeWBA
//! sources. Its commands and events are declared at the bytes level, as on
//! STM32WB; it has no system channel, so `shci` is STM32WB only.
//!
//! - `aci` declares the ST vendor commands and events, and `aci::AciEvent`
//!   decodes any vendor event. `aci::status` names the BLE stack's own
//!   status codes, which bt-hci shows as unknown.
//! - `event` decodes any event the BLE stack sends, Core or vendor.
//! - `standard` checks bt-hci's Bluetooth Core commands and events against
//!   the catalog, and declares the few commands bt-hci encodes differently.
//! - `shci` declares the system commands and events of the CPU2 system
//!   channel, on STM32WB.
//! - `adv_data` builds advertising and scan response data.
//! - `direct`, with the `direct` feature on STM32WBA, executes commands by
//!   calling the BLE stack library's function for each.
//! - [`wire`] holds the traits and buffers the declarations are built on.
//!
//! # Controller model
//!
//! A transport implements [`bt_hci::controller::Controller`] to read and
//! write packets, and [`bt_hci::controller::ControllerCmdSync`] and
//! [`bt_hci::controller::ControllerCmdAsync`] to execute commands. Bounding
//! those impls with [`catalog::Supported`] restricts them to the commands the
//! selected binary implements, as the catalog describes them. System
//! commands go through the system channel as [`wire::SystemCommand`]s.

#![no_std]
#![allow(async_fn_in_trait)]

// Lets catalog-derived declarations name this crate the same way inside and outside it.
extern crate self as stm32wb_hci;

stm32wb_hci_macros::check_target!();

#[cfg(feature = "_ble")]
pub mod aci;
#[cfg(feature = "_ble")]
pub mod adv_data;
#[doc(hidden)]
pub mod catalog;
#[cfg(all(feature = "direct", feature = "_stm32wba"))]
pub mod direct;
#[cfg(feature = "_ble")]
pub mod event;
#[cfg(feature = "_stm32wb")]
pub mod shci;
#[cfg(feature = "_ble")]
pub mod standard;
pub mod wire;

#[cfg(all(test, feature = "_ble"))]
pub(crate) fn block_on<F: core::future::Future>(future: F) -> F::Output {
    let mut future = core::pin::pin!(future);
    let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
    match future.as_mut().poll(&mut cx) {
        core::task::Poll::Ready(output) => output,
        core::task::Poll::Pending => panic!("in-memory future unexpectedly yielded Pending"),
    }
}
