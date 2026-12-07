#![no_std]
#![no_main]
#![allow(unsafe_op_in_unsafe_fn)]
#![allow(static_mut_refs)]

use crate::transport::ControllerAdapter;
use bt_hci::ControllerToHostPacket;
use bt_hci::cmd::controller_baseband::Reset;
use bt_hci::controller::{Controller, ControllerCmdSync};
use defmt::{error, info};
use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_stm32::{
    bind_interrupts,
    ipcc::{Config as IpccConfig, ReceiveInterruptHandler, TransmitInterruptHandler},
    rcc::WPAN_DEFAULT,
};
use stm32wb_hci::{
    aci::{
        durations::{AdvInterval, PreferredConnInterval},
        flags::Role,
        gap::{GapInit, GapSetDiscoverable, GapSetDiscoverableParams},
        gatt::GattInit,
        hal::HalWriteConfigData,
        status::StatusError,
        values::{AdvertisingType, ConfigDataOffset, OwnAddressType, Privacy},
    },
    adv_data::local_name_structure,
    event::BleEvent,
    shci::{BleInit, ReadyResponse},
    wire::OrUnknown,
};

use {defmt_rtt as _, panic_probe as _};

mod transport;

bind_interrupts!(struct Irqs {
    IPCC_C1_RX => ReceiveInterruptHandler;
    IPCC_C1_TX => TransmitInterruptHandler;
});

#[embassy_executor::task]
async fn release_event_buffers(mut mm: transport::MemoryManager<'static>) -> ! {
    mm.run_queue().await
}

#[embassy_executor::main(
    executor = "embassy_stm32::executor::Executor",
    entry = "cortex_m_rt::entry"
)]
async fn main(spawner: Spawner) {
    let mut config = embassy_stm32::Config::default();
    config.rcc = WPAN_DEFAULT;
    let p = embassy_stm32::init(config);

    // This transport module is a stripped-down version of embassy-stm32-wpan.
    // It keeps only what this example needs: CPU2 startup, memory-buffer release,
    // SHCI BLE init, and raw BLE HCI command/event transport.
    let (mut sys, ble, mm) = transport::init(p.IPCC, Irqs, IpccConfig::default());

    // CPU2 must announce that wireless firmware is running before SHCI commands are valid.
    info!("wait CPU2 ready event");
    match sys.read_ready().await {
        Ok(OrUnknown::Known(ReadyResponse::WirelessFwRunning)) => {
            info!("wireless firmware running")
        }
        Ok(_) => {
            error!("CPU2 not running wireless firmware");
            return;
        }
        Err(()) => {
            error!("bad CPU2 ready event");
            return;
        }
    }

    // CPU2 owns event buffers until host returns them through the memory-manager channel.
    match release_event_buffers(mm) {
        Ok(task) => spawner.spawn(task),
        Err(_) => {
            error!("failed to spawn memory manager");
            return;
        }
    }

    if let Err(err) = sys.command(&BleInit::default()).await {
        error!("BLE stack init failed: {}", err);
        return;
    }

    let ble = ControllerAdapter::new(ble);

    join(
        async {
            loop {
                let mut buf = ();
                // Core events decode with bt-hci, vendor events with `AciEvent`.
                match ble.read(&mut buf).await {
                    Ok(ControllerToHostPacket::Event(packet)) => {
                        match BleEvent::from_packet(packet) {
                            Ok(BleEvent::Vendor(event)) => info!("vendor event: {}", event),
                            Ok(BleEvent::Core(event)) => info!("core event: {}", event),
                            Err(_) => error!("undecodable event"),
                        }
                    }
                    Ok(packet) => info!("packet: {}", packet),
                    Err(error) => error!("read failed: {}", error),
                }
            }
        },
        async {
            defmt::info!("hci: reset");
            // From this point `ble` executes the bt-hci commands the selected target's
            // wireless binary implements: Core ones from bt-hci, vendor ones from `aci`.
            let response = ble.exec(&Reset::new()).await;
            defmt::info!("{}", response.is_ok());

            defmt::info!("hci: write config data");
            // The public address, least significant byte first.
            let public_address = [0xE7, 0xCA, 0x10, 0x01, 0x00, 0xE1];
            let response =
                match HalWriteConfigData::entry(ConfigDataOffset::PublicAddress, &public_address) {
                    Some(command) => ble.exec(&command).await.is_ok(),
                    None => false,
                };
            defmt::info!("{}", response);

            defmt::info!("hci: init gatt");
            let response = ble.exec(&GattInit::new()).await;
            defmt::info!("{}", response.is_ok());

            defmt::info!("hci: init gap");
            // Peripheral role, without privacy, with an 8-byte device name.
            let response = ble
                .exec(&GapInit::new(Role::PERIPHERAL, Privacy::Disabled, 8))
                .await;
            defmt::info!("{}", response.is_ok());

            defmt::info!("hci: advertise");
            let name = local_name_structure::<32>(b"STM32WB", true).unwrap();
            let interval = AdvInterval::from_millis(100).unwrap();
            let command = GapSetDiscoverable::try_from(GapSetDiscoverableParams {
                advertising_type: AdvertisingType::ConnectableUndirected,
                advertising_interval_min: interval,
                advertising_interval_max: interval,
                own_address_type: OwnAddressType::Public,
                advertising_filter_policy: 0,
                local_name: &name,
                service_uuid_list: &[],
                conn_interval_min: PreferredConnInterval::OMITTED,
                conn_interval_max: PreferredConnInterval::OMITTED,
            })
            .unwrap();
            // A failure names the BLE stack's status codes, which bt-hci
            // shows as unknown.
            match ble.exec(&command).await {
                Ok(_) => info!("advertising"),
                Err(bt_hci::cmd::Error::Hci(error)) => {
                    error!("advertising failed: {}", StatusError::from(error))
                }
                Err(bt_hci::cmd::Error::Io(error)) => error!("advertising failed: {}", error),
            }

            info!("BLE HCI ready");
        },
    )
    .await;
}
