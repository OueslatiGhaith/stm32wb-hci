//! Types standing for the flags the vendor commands document for their
//! parameters.
//!
//! Each is declared with [`wire_flags!`](crate::wire_flags), and every
//! command using one checks at compile time, on every target, that each of
//! its flags is a bit the catalog documents for that parameter on STM32WB. A
//! flag only some releases document exists only in them.

use crate::wire_flags;

wire_flags! {
    /// The GAP roles a device takes.
    pub struct Role: u8 {
        /// Peripheral.
        const PERIPHERAL = 0x01;
        /// Broadcaster.
        const BROADCASTER = 0x02;
        /// Central.
        const CENTRAL = 0x04;
        /// Observer.
        const OBSERVER = 0x08;
    }
}

wire_flags! {
    /// The GAP events the host receives.
    pub struct GapEventMask: u16 {
        /// `ACI_GAP_LIMITED_DISCOVERABLE_EVENT`.
        const LIMITED_DISCOVERABLE = 0x0001;
        /// `ACI_GAP_PAIRING_COMPLETE_EVENT`.
        const PAIRING_COMPLETE = 0x0002;
        /// `ACI_GAP_PASS_KEY_REQ_EVENT`.
        const PASS_KEY_REQUEST = 0x0004;
        /// `ACI_GAP_AUTHORIZATION_REQ_EVENT`.
        const AUTHORIZATION_REQUEST = 0x0008;
        /// `ACI_GAP_PERIPHERAL_SECURITY_INITIATED_EVENT`, before STM32WB
        /// 1.22.0 and STM32WBA 1.6.0.
        #[cfg(any(wb_before_1_22_0, wba_before_1_6_0))]
        const PERIPHERAL_SECURITY_INITIATED = 0x0010;
        /// `ACI_GAP_BOND_LOST_EVENT`.
        const BOND_LOST = 0x0020;
        /// `ACI_GAP_PROC_COMPLETE_EVENT`.
        const PROCEDURE_COMPLETE = 0x0080;
        /// `ACI_L2CAP_CONNECTION_UPDATE_REQ_EVENT`.
        const L2CAP_CONNECTION_UPDATE_REQUEST = 0x0100;
        /// `ACI_L2CAP_CONNECTION_UPDATE_RESP_EVENT`.
        const L2CAP_CONNECTION_UPDATE_RESPONSE = 0x0200;
        /// `ACI_L2CAP_PROC_TIMEOUT_EVENT`.
        const L2CAP_PROCEDURE_TIMEOUT = 0x0400;
        /// `ACI_GAP_ADDR_NOT_RESOLVED_EVENT`.
        const ADDRESS_NOT_RESOLVED = 0x0800;
    }
}

wire_flags! {
    /// The primary advertising channels to use.
    pub struct AdvChannelMap: u8 {
        /// Channel 37.
        const CHANNEL_37 = 0x01;
        /// Channel 38.
        const CHANNEL_38 = 0x02;
        /// Channel 39.
        const CHANNEL_39 = 0x04;
    }
}

wire_flags! {
    /// How an advertising set is configured.
    pub struct AdvMode: u8 {
        /// Advertise with the random address set for this advertising set.
        const SPECIFIC_RANDOM_ADDRESS = 0x01;
        /// Use LE Coded as the primary advertising PHY, on STM32WBA from
        /// 1.2.0.
        #[cfg(wba_since_1_2_0)]
        const LE_CODED_PRIMARY = 0x02;
    }
}

wire_flags! {
    /// How `aci_gap_adv_set_configuration_v2` configures an advertising set.
    pub struct AdvModeV2: u8 {
        /// Advertise with the random address set for this advertising set.
        const SPECIFIC_RANDOM_ADDRESS = 0x01;
    }
}

wire_flags! {
    /// The properties of an advertising set's advertising events.
    pub struct AdvEventProperties: u16 {
        /// Connectable advertising.
        const CONNECTABLE = 0x0001;
        /// Scannable advertising.
        const SCANNABLE = 0x0002;
        /// Directed advertising.
        const DIRECTED = 0x0004;
        /// High duty cycle directed connectable advertising.
        const HIGH_DUTY_CYCLE_DIRECTED = 0x0008;
        /// Use legacy advertising PDUs.
        const LEGACY = 0x0010;
        /// Anonymous advertising.
        const ANONYMOUS = 0x0020;
        /// Include the transmit power in at least one advertising PDU.
        const INCLUDE_TX_POWER = 0x0040;
    }
}

wire_flags! {
    /// The PHYs to scan advertisements on.
    pub struct ScanningPhys: u8 {
        /// LE 1M.
        const LE_1M = 0x01;
        /// LE Coded. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const LE_CODED = 0x04;
    }
}

wire_flags! {
    /// The PHYs to connect with: LE 1M and LE Coded also scan connectable
    /// advertisements.
    pub struct InitiatingPhys: u8 {
        /// LE 1M.
        const LE_1M = 0x01;
        /// LE 2M.
        const LE_2M = 0x02;
        /// LE Coded. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const LE_CODED = 0x04;
    }
}

wire_flags! {
    /// The properties of a characteristic.
    pub struct CharProperties: u8 {
        /// `CHAR_PROP_BROADCAST`.
        const BROADCAST = 0x01;
        /// `CHAR_PROP_READ`.
        const READ = 0x02;
        /// `CHAR_PROP_WRITE_WITHOUT_RESP`.
        const WRITE_WITHOUT_RESPONSE = 0x04;
        /// `CHAR_PROP_WRITE`.
        const WRITE = 0x08;
        /// `CHAR_PROP_NOTIFY`.
        const NOTIFY = 0x10;
        /// `CHAR_PROP_INDICATE`.
        const INDICATE = 0x20;
        /// `CHAR_PROP_SIGNED_WRITE`: authenticated signed writes, which
        /// STM32WB dropped in 1.25.0 and STM32WBA in 1.10.0.
        #[cfg(not(any(wb_since_1_25_0, wba_since_1_10_0)))]
        const SIGNED_WRITE = 0x40;
        /// `CHAR_PROP_EXT`: extended properties.
        const EXTENDED_PROPERTIES = 0x80;
    }
}

wire_flags! {
    /// What reading or writing an attribute requires.
    pub struct SecurityPermissions: u8 {
        /// `AUTHEN_READ`.
        const AUTHENTICATED_READ = 0x01;
        /// `AUTHOR_READ`.
        const AUTHORIZED_READ = 0x02;
        /// `ENCRY_READ`.
        const ENCRYPTED_READ = 0x04;
        /// `AUTHEN_WRITE`.
        const AUTHENTICATED_WRITE = 0x08;
        /// `AUTHOR_WRITE`.
        const AUTHORIZED_WRITE = 0x10;
        /// `ENCRY_WRITE`.
        const ENCRYPTED_WRITE = 0x20;
        /// `SC_READ`: reading requires a Secure Connections link, on STM32WB
        /// from 1.24.0 and STM32WBA from 1.8.0.
        #[cfg(any(wb_since_1_24_0, wba_since_1_8_0))]
        const SECURE_CONNECTIONS_READ = 0x40;
        /// `SC_WRITE`: writing requires a Secure Connections link, on
        /// STM32WB from 1.24.0 and STM32WBA from 1.8.0.
        #[cfg(any(wb_since_1_24_0, wba_since_1_8_0))]
        const SECURE_CONNECTIONS_WRITE = 0x80;
    }
}

wire_flags! {
    /// How a client may access an attribute.
    pub struct AccessPermissions: u8 {
        /// `READ`.
        const READ = 0x01;
        /// `WRITE`.
        const WRITE = 0x02;
        /// `WRITE_WO_RESP`.
        const WRITE_WITHOUT_RESPONSE = 0x04;
        /// `SIGNED_WRITE`, which STM32WB dropped in 1.25.0 and STM32WBA in
        /// 1.10.0.
        #[cfg(not(any(wb_since_1_25_0, wba_since_1_10_0)))]
        const SIGNED_WRITE = 0x08;
    }
}

wire_flags! {
    /// The GATT events a characteristic raises.
    pub struct GattEventMask: u8 {
        /// `GATT_NOTIFY_ATTRIBUTE_WRITE`.
        const ATTRIBUTE_WRITE = 0x01;
        /// `GATT_NOTIFY_WRITE_REQ_AND_WAIT_FOR_APPL_RESP`.
        const WRITE_REQUEST_AND_WAIT_FOR_RESPONSE = 0x02;
        /// `GATT_NOTIFY_READ_REQ_AND_WAIT_FOR_APPL_RESP`.
        const READ_REQUEST_AND_WAIT_FOR_RESPONSE = 0x04;
        /// `GATT_NOTIFY_NOTIFICATION_COMPLETION`, from 1.17.0, and
        /// STM32CubeWBA 1.1.0.
        #[cfg(any(wb_since_1_17_0, wba_since_1_1_0))]
        const NOTIFICATION_COMPLETION = 0x08;
    }
}

wire_flags! {
    /// The GATT events a characteristic descriptor raises. Unlike a
    /// characteristic, it cannot report that a notification completed.
    pub struct GattDescEventMask: u8 {
        /// `GATT_NOTIFY_ATTRIBUTE_WRITE`.
        const ATTRIBUTE_WRITE = 0x01;
        /// `GATT_NOTIFY_WRITE_REQ_AND_WAIT_FOR_APPL_RESP`.
        const WRITE_REQUEST_AND_WAIT_FOR_RESPONSE = 0x02;
        /// `GATT_NOTIFY_READ_REQ_AND_WAIT_FOR_APPL_RESP`.
        const READ_REQUEST_AND_WAIT_FOR_RESPONSE = 0x04;
    }
}

wire_flags! {
    /// How an updated characteristic value reaches the client; empty to
    /// notify no one.
    pub struct UpdateType: u8 {
        /// Notification.
        const NOTIFICATION = 0x01;
        /// Indication.
        const INDICATION = 0x02;
    }
}

wire_flags! {
    /// The radio activities the radio activity event reports.
    pub struct RadioActivityMask: u16 {
        /// Idle.
        const IDLE = 0x0001;
        /// Advertising.
        const ADVERTISING = 0x0002;
        /// Peripheral connection.
        const PERIPHERAL_CONNECTION = 0x0004;
        /// Scanning.
        const SCANNING = 0x0008;
        /// Central connection.
        const CENTRAL_CONNECTION = 0x0020;
        /// TX test mode.
        const TX_TEST_MODE = 0x0040;
        /// RX test mode.
        const RX_TEST_MODE = 0x0080;
        /// Periodic advertising. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const PERIODIC_ADVERTISING = 0x0200;
        /// Periodic sync. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const PERIODIC_SYNC = 0x0400;
        /// ISO broadcast. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const ISO_BROADCAST = 0x0800;
        /// ISO sync. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const ISO_SYNC = 0x1000;
        /// ISO peripheral connection. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const ISO_PERIPHERAL_CONNECTION = 0x2000;
        /// ISO central connection. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const ISO_CENTRAL_CONNECTION = 0x4000;
    }
}

wire_flags! {
    /// The HAL events the host receives.
    pub struct HalEventMask: u32 {
        /// `ACI_HAL_SCAN_REQ_REPORT_EVENT`. STM32WB only, except that
        /// STM32WBA documents it too before 1.5.0.
        #[cfg(any(feature = "_stm32wb", wba_before_1_5_0))]
        const SCAN_REQUEST_REPORT = 0x0000_0001;
        /// `ACI_HAL_SYNC_EVENT`. STM32WBA only.
        #[cfg(feature = "_stm32wba")]
        const SYNC = 0x0000_0002;
    }
}

wire_flags! {
    /// The options the wireless binary restarts with.
    pub struct ResetOptions: u32 {
        /// Link layer only mode.
        const LL_ONLY = 0x0000_0001;
        /// No service change description.
        const NO_SERVICE_CHANGE_DESCRIPTION = 0x0000_0002;
        /// The device name is read-only.
        const DEVICE_NAME_READ_ONLY = 0x0000_0004;
        /// Support extended advertising.
        const EXTENDED_ADVERTISING = 0x0000_0008;
        /// Support channel selection algorithm #2. STM32WB only.
        #[cfg(feature = "_stm32wb")]
        const CHANNEL_SELECTION_ALGORITHM_2 = 0x0000_0010;
        /// Reduced GATT database in NVM.
        const REDUCED_GATT_DATABASE = 0x0000_0020;
        /// Support GATT caching.
        const GATT_CACHING = 0x0000_0040;
        /// Support LE Power Class 1 (not available in RCP mode).
        const LE_POWER_CLASS_1 = 0x0000_0080;
        /// The appearance is writable.
        const APPEARANCE_WRITABLE = 0x0000_0100;
        /// Support enhanced ATT.
        const ENHANCED_ATT = 0x0000_0200;
        /// Do not expire non-resolvable private addresses, on STM32WB from
        /// 1.25.0.
        #[cfg(wb_since_1_25_0)]
        const NO_NRPA_TIMEOUT = 0x0000_0400;
        /// Support Connected Isochronous Streams, on STM32WBA from 1.11.0.
        #[cfg(wba_since_1_11_0)]
        const CONNECTED_ISOCHRONOUS_STREAM = 0x0001_0000;
        /// Support Broadcast Isochronous Streams, on STM32WBA from 1.11.0.
        #[cfg(wba_since_1_11_0)]
        const BROADCAST_ISOCHRONOUS_STREAM = 0x0002_0000;
        /// Support Periodic Advertising with Responses, on STM32WBA from
        /// 1.11.0.
        #[cfg(wba_since_1_11_0)]
        const PERIODIC_ADVERTISING_WITH_RESPONSES = 0x0004_0000;
        /// Support Channel Sounding, on STM32WBA from 1.11.0.
        #[cfg(wba_since_1_11_0)]
        const CHANNEL_SOUNDING = 0x0008_0000;
    }
}

wire_flags! {
    /// Priority configuration mask for `aci_hal_pta_set_priority`.
    ///
    /// Bits `0x0000_0004`, `0x0000_0008`, and `0x0000_0010` select different
    /// fields depending on [`PtaPriorityMode`](crate::aci::values::PtaPriorityMode);
    /// mode-specific aliases are provided as associated constants.
    pub struct PtaPriorityMask: u32 {
        /// Force high priority value (modes 0 to 7).
        const FORCED_PRIORITY_HIGH_VALUE = 0x0000_0001;
        /// Force low priority value (modes 0 to 7).
        const FORCED_PRIORITY_LOW_VALUE = 0x0000_0002;
        /// Connectable advertising priority (mode 0); also
        /// [`LINK_LOSS_LIMIT`](Self::LINK_LOSS_LIMIT),
        /// [`ISO_PROTECT_ALL`](Self::ISO_PROTECT_ALL), and
        /// [`CS_MULTI_STEPS`](Self::CS_MULTI_STEPS).
        const GENERIC_CONN_ADV = 0x0000_0004;
        /// Non-connectable advertising priority (mode 0); also
        /// [`LINK_MULTI_SLOT`](Self::LINK_MULTI_SLOT) and
        /// [`ISO_PROTECT_RTN_ONLY`](Self::ISO_PROTECT_RTN_ONLY).
        const GENERIC_NON_CONN_ADV = 0x0000_0008;
        /// Scanning priority (mode 0); also
        /// [`ISO_LINK_LOSS_LIMIT`](Self::ISO_LINK_LOSS_LIMIT).
        const GENERIC_SCAN = 0x0000_0010;
        /// Periodic advertising head priority (mode 0).
        const GENERIC_PER_ADV_HEAD = 0x0000_0020;
        /// Periodic advertising train priority (mode 0).
        const GENERIC_PER_ADV_TRAIN = 0x0000_0040;
        /// BIS broadcast priority (mode 0).
        const GENERIC_BIS_BROADCAST = 0x0000_0080;
        /// Periodic sync establishment priority (mode 0).
        const GENERIC_SYNCING = 0x0000_0100;
        /// Periodic synced state priority (mode 0).
        const GENERIC_SYNCED = 0x0000_0200;
        /// BIS sync priority (mode 0).
        const GENERIC_BIS_SYNC = 0x0000_0400;
        /// ACL setup priority (mode 0).
        const GENERIC_ACL_SETUP = 0x0000_0800;
        /// CIS setup priority (mode 0).
        const GENERIC_CIS_SETUP = 0x0000_1000;
        /// Initiating priority (mode 0).
        const GENERIC_INITIATING = 0x0000_2000;
        /// Default priority (mode 0).
        const GENERIC_DEFAULT_PRIORITY = 0x0000_4000;
    }
}

impl PtaPriorityMask {
    /// Link loss limit configuration (modes 2 and 3).
    pub const LINK_LOSS_LIMIT: Self = Self::GENERIC_CONN_ADV;
    /// Multi-slot configuration (modes 2 and 3).
    pub const LINK_MULTI_SLOT: Self = Self::GENERIC_NON_CONN_ADV;
    /// Protect all ISO subevents (modes 4 and 5).
    pub const ISO_PROTECT_ALL: Self = Self::GENERIC_CONN_ADV;
    /// Protect ISO retransmissions only (modes 4 and 5).
    pub const ISO_PROTECT_RTN_ONLY: Self = Self::GENERIC_NON_CONN_ADV;
    /// ISO link loss limit configuration (modes 4 and 5).
    pub const ISO_LINK_LOSS_LIMIT: Self = Self::GENERIC_SCAN;
    /// Channel Sounding multi-step configuration (modes 6 and 7).
    pub const CS_MULTI_STEPS: Self = Self::GENERIC_CONN_ADV;
}

wire_flags! {
    /// Properties of periodic advertising in `aci_gap_adv_set_periodic_parameters`.
    pub struct PeriodicAdvProperties: u16 {
        /// Include the transmit power in the advertising PDU.
        const INCLUDE_TX_POWER = 0x0040;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::format;

    use bt_hci::{FromHciBytes, FromHciBytesError, WriteHci};

    use super::*;
    use crate::aci::values::{AddressType, Privacy};
    use crate::wire::{
        HciWireType, OrUnknown, documented_flags_declared, documented_values_declared,
        flags_documented, is_opaque, values_documented,
    };

    #[test]
    fn flags_encode_as_their_bits() {
        let role = Role::PERIPHERAL | Role::CENTRAL;
        let mut buffer = [0u8; 2];
        role.write_hci(&mut buffer[..1]).unwrap();
        assert_eq!(buffer[0], 0x05);
        assert_eq!(Role::from_hci_bytes_complete(&[0x05]).unwrap(), role);
        assert_eq!(
            Role::from_hci_bytes_complete(&[0x10]),
            Err(FromHciBytesError::InvalidValue)
        );
        RadioActivityMask::all().write_hci(&mut buffer[..]).unwrap();
        #[cfg(feature = "_stm32wb")]
        assert_eq!(buffer, [0xEF, 0x00]);
        #[cfg(feature = "_stm32wba")]
        assert_eq!(buffer, [0xEF, 0x7E]);
        assert_eq!(<RadioActivityMask as HciWireType>::WIDTH, 2);
        assert!(role.contains(Role::CENTRAL) && !role.contains(Role::OBSERVER));
        assert_eq!(format!("{role:?}").as_str(), "Role(PERIPHERAL | CENTRAL)");
        assert_eq!(format!("{:?}", Role::empty()).as_str(), "Role(empty)");
        assert_eq!(
            OrUnknown::<Role>::from_hci_bytes_complete(&[0x15]).unwrap(),
            OrUnknown::Unknown(0x15),
            "a fallback keeps undocumented bits"
        );
    }

    #[test]
    fn flag_set_operations_preserve_documented_bits() {
        let mut role = Role::PERIPHERAL | Role::CENTRAL;
        assert!(role.intersects(Role::CENTRAL | Role::OBSERVER));
        assert!(!role.intersects(Role::OBSERVER | Role::BROADCASTER));

        assert_eq!(role - Role::CENTRAL, Role::PERIPHERAL);
        assert_eq!(
            role ^ (Role::CENTRAL | Role::OBSERVER),
            Role::PERIPHERAL | Role::OBSERVER
        );
        assert_eq!(!role, Role::BROADCASTER | Role::OBSERVER);
        assert_eq!((!Role::empty()).bits(), Role::all().bits());

        role -= Role::CENTRAL;
        assert_eq!(role, Role::PERIPHERAL);
        role.insert(Role::OBSERVER);
        assert_eq!(role, Role::PERIPHERAL | Role::OBSERVER);
        role.remove(Role::PERIPHERAL);
        assert_eq!(role, Role::OBSERVER);
        role.set(Role::CENTRAL, true);
        role.set(Role::OBSERVER, false);
        assert_eq!(role, Role::CENTRAL);
        role.toggle(Role::CENTRAL | Role::BROADCASTER);
        assert_eq!(role, Role::BROADCASTER);
        role ^= Role::BROADCASTER | Role::PERIPHERAL;
        assert_eq!(role, Role::PERIPHERAL);
    }

    #[test]
    fn every_flag_must_be_documented() {
        assert!(flags_documented::<Role>(0x0F));
        assert!(!flags_documented::<Role>(0x07), "observer is undocumented");
        assert!(flags_documented::<bool>(0x01), "a bool sets bit 0 or none");
        assert!(!flags_documented::<Privacy>(0x01), "privacy sets bit 1");
        assert!(flags_documented::<AddressType>(0x01));
        assert!(
            !values_documented::<Role>(&[(0, 0x0F)]),
            "a value list names no combinations"
        );
        assert!(!is_opaque::<Role>());
        assert!(flags_documented::<u8>(0), "integers stand for no flags");
    }

    #[test]
    fn every_documented_flag_must_be_declared() {
        assert!(documented_flags_declared::<Role>(0x0F));
        assert!(
            !documented_flags_declared::<Role>(0x1F),
            "0x10 cannot be sent"
        );
        assert!(
            !documented_values_declared::<Role>(&[(0, 0x0F)]),
            "flags declare no values"
        );
    }

    #[cfg(feature = "fw_1_24_0")]
    #[test]
    fn later_releases_have_the_flags_they_add() {
        let permissions = SecurityPermissions::SECURE_CONNECTIONS_READ;
        assert_eq!(SecurityPermissions::all().bits(), 0xFF);
        assert_eq!(GattEventMask::all().bits(), 0x0F);
        assert_eq!(GapEventMask::all().bits(), 0x0FAF);
        assert_eq!(GapEventMask::from_bits(0x0010), None);
        assert_eq!(
            format!("{permissions:?}").as_str(),
            "SecurityPermissions(SECURE_CONNECTIONS_READ)"
        );
    }

    #[cfg(feature = "fw_1_16_0")]
    #[test]
    fn earlier_releases_lack_the_flags_added_later() {
        assert_eq!(SecurityPermissions::all().bits(), 0x3F);
        assert_eq!(GattEventMask::all().bits(), 0x07);
        assert_eq!(GapEventMask::all().bits(), 0x0FBF);
        assert_eq!(GattEventMask::from_bits(0x08), None);
        assert!(!flags_documented::<GapEventMask>(0x0FAF));
    }

    #[cfg(wba_since_1_11_0)]
    #[test]
    fn wba_1_11_0_adds_feature_reset_options() {
        let options = ResetOptions::CONNECTED_ISOCHRONOUS_STREAM
            | ResetOptions::BROADCAST_ISOCHRONOUS_STREAM
            | ResetOptions::PERIODIC_ADVERTISING_WITH_RESPONSES
            | ResetOptions::CHANNEL_SOUNDING;
        assert_eq!(options.bits(), 0x000F_0000);
        assert_eq!(ResetOptions::all().bits(), 0x000F_03EF);
    }
}
