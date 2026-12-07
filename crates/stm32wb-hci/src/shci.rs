//! ST system (SHCI) commands, sent on the CPU2 system channel, in opcode
//! order, and the system events it delivers, in code order.
//!
//! Each command implements [`SystemCommand`](crate::wire::SystemCommand)
//! rather than bt-hci's `Cmd`: the system channel has its own command buffer,
//! and several system opcodes are also ACI opcodes. Addresses the wireless
//! CPU reads, such as [`BleInit`]'s buffers, are `u32`s.
//!
//! Each event implements [`SystemEvent`](crate::wire::SystemEvent), and
//! [`ShciEvent`] decodes any of them from the payload of a system event
//! packet, which starts with the sub-event code.
//!
//! System commands and events are available on STM32WB for any `fw_*`
//! release, without requiring a BLE `stack-*` profile.

use stm32wb_hci_macros::{check_shci_statuses, system_command, system_event, system_events};

use crate::wire::OrUnknown;
use crate::wire_values;

wire_values! {
    /// Status code returned by an SHCI command (`SHCI_CmdStatus_t`).
    pub enum ShciStatus: u8 {
        /// Command succeeded.
        Success = 0x00,
        /// Unknown SHCI command.
        UnknownCommand = 0x01,
        /// Memory capacity exceeded.
        MemoryCapacityExceeded = 0x07,
        /// Unsupported feature.
        UnsupportedFeature = 0x11,
        /// Invalid HCI command parameters.
        InvalidHciCommandParams = 0x12,
        /// Invalid parameters (CubeWB releases before 1.13.0).
        InvalidParams = 0x42,
        /// Invalid parameters (CubeWB releases from 1.13.0).
        InvalidParamsV2 = 0x92,
        /// FUS command not supported.
        FusCommandNotSupported = 0xFF,
    }
}

check_shci_statuses!(ShciStatus);

wire_values! {
    /// Error code reported by [`FusGetState`] (`SHCI_FUS_GetState_ErrorCode_t`).
    pub enum FusErrorCode: u8 {
        /// No error.
        NoError = 0x00,
        /// Firmware image not found.
        ImgNotFound = 0x01,
        /// Firmware image corrupt.
        ImgCorrupt = 0x02,
        /// Firmware image not authentic.
        ImgNotAuthentic = 0x03,
        /// Not enough space for the firmware image.
        ImgNotEnoughSpace = 0x04,
        /// Image operation aborted by the user.
        ImageUsrAbort = 0x05,
        /// Flash erase error during image operation.
        ImageErsError = 0x06,
        /// Flash write error during image operation.
        ImageWrtError = 0x07,
        /// ST authentication tag not found.
        AuthTagStNotFound = 0x08,
        /// Customer authentication tag not found.
        AuthTagCustNotFound = 0x09,
        /// Authentication key is locked.
        AuthKeyLocked = 0x0A,
        /// Firmware rollback prevented.
        FwRollbackError = 0x11,
        /// FUS is busy, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        Busy = 0x12,
        /// Customer key storage operation not allowed, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        CksOperationNotAllowed = 0x13,
        /// Invalid option bytes, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        InvalidOb = 0xF8,
        /// Invalid argument, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        InvalidArgument = 0xF9,
        /// USB interface obsolete, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        UsbObsolete = 0xFA,
        /// Critical failure, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        CriticalFailure = 0xFB,
        /// Operation forbidden, from 1.25.0.
        #[cfg(wb_since_1_25_0)]
        Forbidden = 0xFC,
        /// FUS is not running (the wireless stack is running).
        StateNotRunning = 0xFE,
        /// Unknown error.
        Unknown = 0xFF,
    }
}

wire_values! {
    /// Flash erase window state for [`FlashEraseActivity`] (`SHCI_EraseActivity_t`).
    pub enum EraseActivity: u8 {
        /// Flash erase activity ended.
        Off = 0x00,
        /// Flash erase activity started.
        On = 0x01,
    }
}

wire_values! {
    /// Active wireless stack in concurrent operation (`SHCI_C2_CONCURRENT_Mode_Param_t`).
    pub enum ConcurrentMode: u8 {
        /// Enable BLE.
        Ble = 0x00,
        /// Enable Thread.
        Thread = 0x01,
        /// Enable Zigbee.
        Zigbee = 0x02,
        /// Enable 802.15.4 MAC.
        Mac = 0x03,
    }
}

wire_values! {
    /// Wireless stack selector for flash NVM and radio low-power commands (`SHCI_C2_FLASH_Ip_t`).
    pub enum FlashIp: u8 {
        /// BLE stack.
        Ble = 0x00,
        /// Thread stack.
        Thread = 0x01,
        /// Zigbee stack.
        Zigbee = 0x02,
    }
}

wire_values! {
    /// Flash access arbitration source (`SHCI_C2_SET_FLASH_ACTIVITY_CONTROL_Source_t`).
    pub enum FlashActivityControl: u8 {
        /// Arbitrate flash access using PES.
        Pes = 0x00,
        /// Arbitrate flash access using hardware semaphore 7.
        Sem7 = 0x01,
    }
}

wire_values! {
    /// System clock transition requested by [`SetSystemClock`] (`SHCI_C2_SET_SYSTEM_CLOCK_Cmd_Param_t`).
    pub enum SystemClock: u8 {
        /// Switch from HSE to PLL.
        HseToPll = 0x00,
        /// Switch from PLL to HSE, keeping PLL on.
        PllOnToHse = 0x01,
        /// Switch from PLL to HSE, turning PLL off.
        PllOffToHse = 0x02,
    }
}

wire_values! {
    /// Firmware reported as running by [`ReadyEvent`] (`SHCI_SysEvt_Ready_Rsp_t`).
    pub enum ReadyResponse: u8 {
        /// Wireless stack firmware is running.
        WirelessFwRunning = 0x00,
        /// Firmware upgrade service (FUS) is running.
        FusFwRunning = 0x01,
        /// NVM backup is running, from 1.24.0.
        #[cfg(wb_since_1_24_0)]
        NvmBackupRunning = 0x10,
        /// NVM restore is running, from 1.24.0.
        #[cfg(wb_since_1_24_0)]
        NvmRestoreRunning = 0x11,
    }
}

wire_values! {
    /// System error code reported by [`ErrorNotifEvent`] (`SCHI_SystemErrCode_t`).
    pub enum SystemError: u8 {
        /// BLE initialization error.
        BleInit = 0x00,
        /// Fatal error in the 802.15.4 LLD driver.
        ThreadLldFatalError = 0x7D,
        /// Unknown Thread command sent by CPU1.
        ThreadUnknownCmd = 0x7E,
        /// Unknown Zigbee command sent by CPU1.
        ZigbeeUnknownCmd = 0xC8,
    }
}

system_command! {
    /// Read the state of the firmware upgrade service (FUS), which also
    /// starts it if the wireless stack is running.
    SHCI_C2_FUS_GetState => FusGetState {} -> FusState {
        error_code: OrUnknown<FusErrorCode>,
    }
}

system_command! {
    /// Install the CPU2 firmware image at `fw_src_add` to `fw_dest_add`.
    /// Either address may be omitted, but the destination is sent only after
    /// the source.
    SHCI_C2_FUS_FwUpgrade => FusFwUpgrade {
        fw_src_add: Option<u32>,
        fw_dest_add: Option<u32>,
    }
}

system_command! {
    /// Delete the wireless stack.
    SHCI_C2_FUS_FwDelete => FusFwDelete {}
}

system_command! {
    /// Replace the key authenticating wireless stack images.
    SHCI_C2_FUS_UpdateAuthKey => FusUpdateAuthKey {
        key_size: u8,
        key_data: [u8; 64],
    }
}

system_command! {
    /// Lock the authentication key, which can then no longer be replaced.
    SHCI_C2_FUS_LockAuthKey => FusLockAuthKey {}
}

system_command! {
    /// Store a user key of up to 32 bytes, returning the index the service
    /// allocates to it. The key type, and an encrypted key's IV, follow the
    /// key.
    SHCI_C2_FUS_StoreUsrKey => FusStoreUsrKey {
        key_data: &'a [u8],
        #[wire(name = "IV")]
        key_type: UserKeyType,
    } -> FusUsrKeyIndex {
        key_index: u8,
    }
}

/// The type of a user key [`FusStoreUsrKey`] stores, written as its
/// `KeyType`, with the IV an encrypted key is sent with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum UserKeyType {
    /// A plain key (`KEYTYPE_SIMPLE`).
    Simple,
    /// A master key (`KEYTYPE_MASTER`), which decrypts encrypted keys.
    Master,
    /// A key encrypted with the master key (`KEYTYPE_ENCRYPTED`), with its
    /// 12-byte IV.
    Encrypted { iv: [u8; 12] },
}

impl crate::wire::HciWireUnion for UserKeyType {
    const VARIANTS: &'static [(u64, usize)] = &[(1, 0), (2, 0), (3, 12)];

    fn selector(&self) -> u64 {
        match self {
            UserKeyType::Simple => 1,
            UserKeyType::Master => 2,
            UserKeyType::Encrypted { .. } => 3,
        }
    }
}

impl bt_hci::WriteHci for UserKeyType {
    fn size(&self) -> usize {
        match self {
            UserKeyType::Simple | UserKeyType::Master => 0,
            UserKeyType::Encrypted { iv } => iv.len(),
        }
    }

    fn write_hci<W: embedded_io::Write>(&self, mut writer: W) -> Result<(), W::Error> {
        match self {
            UserKeyType::Simple | UserKeyType::Master => Ok(()),
            UserKeyType::Encrypted { iv } => writer.write_all(iv),
        }
    }

    async fn write_hci_async<W: embedded_io_async::Write>(
        &self,
        mut writer: W,
    ) -> Result<(), W::Error> {
        match self {
            UserKeyType::Simple | UserKeyType::Master => Ok(()),
            UserKeyType::Encrypted { iv } => writer.write_all(iv).await,
        }
    }
}

system_command! {
    /// Load the stored user key `key_index` into the AES engine.
    SHCI_C2_FUS_LoadUsrKey => FusLoadUsrKey {
        key_index: u8,
    }
}

system_command! {
    /// Start the wireless stack from the firmware upgrade service.
    SHCI_C2_FUS_StartWs => FusStartWs {}
}

system_command! {
    /// Delete the wireless stack and every image the service stores.
    SHCI_C2_FUS_FwPurge => FusFwPurge {}
}

system_command! {
    /// Lock the stored user key `key_index` in the AES engine until reset.
    SHCI_C2_FUS_LockUsrKey => FusLockUsrKey {
        key_index: u8,
    }
}

system_command! {
    /// Unload the stored user key `key_index` from the AES engine.
    SHCI_C2_FUS_UnloadUsrKey => FusUnloadUsrKey {
        key_index: u8,
    }
}

system_command! {
    /// Refuse wireless stack images older than the installed one from now on.
    SHCI_C2_FUS_ActivateAntiRollback => FusActivateAntiRollback {}
}

system_command! {
    /// Start the BLE stack with its memory and radio configuration. Fields
    /// the selected release does not have are not declared.
    SHCI_C2_BLE_Init => BleInit {
        p_ble_buffer_address: u32,
        ble_buffer_size: u32,
        num_attr_record: u16,
        num_attr_serv: u16,
        attr_value_arr_size: u16,
        num_of_links: u8,
        extended_packet_length_enable: u8,
        pr_write_list_size: u8,
        mblock_count: u8,
        att_mtu: u16,
        peripheral_sca: u16,
        central_sca: u8,
        ls_source: u8,
        max_conn_event_length: u32,
        hs_startup_time: u16,
        viterbi_enable: u8,
        options: u8,
        hw_version: u8,
        max_coc_initiator_nbr: u8,
        min_tx_power: i8,
        max_tx_power: i8,
        rx_model_config: u8,
        max_adv_set_nbr: u8,
        max_adv_data_len: u16,
        tx_path_compens: i16,
        rx_path_compens: i16,
        ble_core_version: u8,
        #[wire(since = "1.16.0")]
        options_extension: u8,
        #[wire(since = "1.23.0")]
        max_add_eatt_bearers: u8,
        #[wire(since = "1.24.0")]
        extra_data_buffer: u32,
        #[wire(since = "1.24.0")]
        extra_data_buffer_size: u32,
    }
}

system_command! {
    /// Start the OpenThread stack on the wireless CPU.
    SHCI_C2_THREAD_Init => ThreadInit {}
}

system_command! {
    /// Configure the wireless CPU's debug GPIOs and traces, given the
    /// addresses and sizes of the configuration tables.
    SHCI_C2_DEBUG_Init => DebugInit {
        p_gpio_config: u32,
        p_traces_config: u32,
        p_general_config: u32,
        gpio_config_size: u8,
        traces_config_size: u8,
        general_config_size: u8,
    }
}

system_command! {
    /// Signal that flash erasing starts or ends, so the radio can avoid it.
    SHCI_C2_FLASH_EraseActivity => FlashEraseActivity {
        erase_activity: EraseActivity,
    }
}

system_command! {
    /// Select the active stack mode in concurrent operation.
    SHCI_C2_CONCURRENT_SetMode => ConcurrentSetMode {
        mode: ConcurrentMode,
    }
}

system_command! {
    /// Write the NVM data of the stack `ip` to flash.
    SHCI_C2_FLASH_StoreData => FlashStoreData {
        ip: FlashIp,
    }
}

system_command! {
    /// Erase the NVM data of the stack `ip` from flash.
    SHCI_C2_FLASH_EraseData => FlashEraseData {
        ip: FlashIp,
    }
}

system_command! {
    /// Allow or forbid the radio of the stack `ip` to enter low power mode.
    SHCI_C2_RADIO_AllowLowPower => RadioAllowLowPower {
        ip: FlashIp,
        flag_radio_low_power_on: u8,
    }
}

system_command! {
    /// Start the IEEE 802.15.4 MAC layer on the wireless CPU.
    SHCI_C2_MAC_802_15_4_Init => Mac802154Init {}
}

system_command! {
    /// Restart the wireless stack without resetting the device.
    SHCI_C2_Reinit => Reinit {}
}

system_command! {
    /// Start the Zigbee stack on the wireless CPU.
    SHCI_C2_ZIGBEE_Init => ZigbeeInit {}
}

system_command! {
    /// Start the LLD tests CLI on the wireless CPU, passing up to 255
    /// parameter bytes.
    SHCI_C2_LLDTESTS_Init => LldTestsInit {
        #[wire(name = "p_param")]
        param: &'a [u8],
    }
}

system_command! {
    /// Configure the GPIO controlling an external power amplifier.
    SHCI_C2_ExtpaConfig => ExtpaConfig {
        gpio_port: u32,
        gpio_pin_number: u16,
        gpio_polarity: u8,
        gpio_status: u8,
    }
}

system_command! {
    /// Select whether radio activity or the wireless CPU's semaphore
    /// arbitrates flash access.
    SHCI_C2_SetFlashActivityControl => SetFlashActivityControl {
        source: FlashActivityControl,
    }
}

system_command! {
    /// Start the BLE LLD stack on the wireless CPU, passing up to 255
    /// parameter bytes.
    SHCI_C2_BLE_LLD_Init => BleLldInit {
        #[wire(name = "p_param")]
        param: &'a [u8],
    }
}

system_command! {
    /// Configure the wireless CPU: its options, the system events it reports,
    /// and the addresses of the stacks' NVM data in RAM.
    SHCI_C2_Config => Config {
        payload_cmd_size: u8,
        config1: u8,
        evt_mask1: u8,
        spare1: u8,
        ble_nvm_ram_address: u32,
        thread_nvm_ram_address: u32,
        revision_id: u16,
        device_id: u16,
    }
}

system_command! {
    /// Read the relative time until the next BLE radio event, for concurrent
    /// 802.15.4 scheduling.
    SHCI_C2_CONCURRENT_GetNextBleEvtTime => ConcurrentGetNextBleEvtTime {} -> NextBleEvtTime {
        relative_time: u32,
    }
}

system_command! {
    /// Arm a one-shot [`Concurrent802154Event`] notification for the next
    /// 802.15.4 radio event.
    SHCI_C2_CONCURRENT_EnableNext_802154_EvtNotification => ConcurrentEnableNext802154EvtNotification {}
}

system_command! {
    /// Deinitialize the IEEE 802.15.4 layer before entering Standby mode.
    SHCI_C2_802_15_4_DeInit => Mac802154DeInit {}
}

system_command! {
    /// Switch the system clock source of the wireless CPU.
    SHCI_C2_SetSystemClock => SetSystemClock {
        clock_sel: SystemClock,
    }
}

system_event! {
    /// The wireless CPU has started, reporting which firmware is running.
    SHCI_SUB_EVT_CODE_READY => ReadyEvent {
        sysevt_ready_rsp: OrUnknown<ReadyResponse>,
    }
}

system_event! {
    /// The wireless CPU reports an error it cannot recover from.
    SHCI_SUB_EVT_ERROR_NOTIF => ErrorNotifEvent {
        error_code: OrUnknown<SystemError>,
    }
}

system_event! {
    /// The BLE stack updated the NVM data it keeps in SRAM, from
    /// `start_address` over `size` bytes.
    SHCI_SUB_EVT_BLE_NVM_RAM_UPDATE => BleNvmRamUpdateEvent {
        start_address: u32,
        size: u32,
    }
}

system_event! {
    /// The OpenThread stack updated the NVM data it keeps in SRAM, from
    /// `start_address` over `size` bytes.
    SHCI_SUB_EVT_THREAD_NVM_RAM_UPDATE => ThreadNvmRamUpdateEvent {
        start_address: u32,
        size: u32,
    }
}

system_event! {
    /// The wireless CPU is about to write `number_of_words` words to flash.
    SHCI_SUB_EVT_NVM_START_WRITE => NvmStartWriteEvent {
        number_of_words: u32,
    }
}

system_event! {
    /// The wireless CPU finished writing to flash.
    SHCI_SUB_EVT_NVM_END_WRITE => NvmEndWriteEvent {}
}

system_event! {
    /// The wireless CPU is about to erase `number_of_sectors` flash sectors.
    SHCI_SUB_EVT_NVM_START_ERASE => NvmStartEraseEvent {
        number_of_sectors: u32,
    }
}

system_event! {
    /// The wireless CPU finished erasing flash.
    SHCI_SUB_EVT_NVM_END_ERASE => NvmEndEraseEvent {}
}

system_event! {
    /// One-shot notification for the next 802.15.4 radio event, armed by
    /// [`ConcurrentEnableNext802154EvtNotification`].
    SHCI_SUB_EVT_CODE_CONCURRENT_802154_EVT => Concurrent802154Event {}
}

system_events! {
    /// Every ST system event the selected target emits. Decode one from the
    /// payload of a system event packet with
    /// [`ShciEvent::from_system_params`].
    pub enum ShciEvent<'a> {
        SHCI_SUB_EVT_CODE_READY => Ready(ReadyEvent),
        SHCI_SUB_EVT_ERROR_NOTIF => ErrorNotif(ErrorNotifEvent),
        SHCI_SUB_EVT_BLE_NVM_RAM_UPDATE => BleNvmRamUpdate(BleNvmRamUpdateEvent),
        SHCI_SUB_EVT_THREAD_NVM_RAM_UPDATE => ThreadNvmRamUpdate(ThreadNvmRamUpdateEvent),
        SHCI_SUB_EVT_NVM_START_WRITE => NvmStartWrite(NvmStartWriteEvent),
        SHCI_SUB_EVT_NVM_END_WRITE => NvmEndWrite(NvmEndWriteEvent),
        SHCI_SUB_EVT_NVM_START_ERASE => NvmStartErase(NvmStartEraseEvent),
        SHCI_SUB_EVT_NVM_END_ERASE => NvmEndErase(NvmEndEraseEvent),
        SHCI_SUB_EVT_CODE_CONCURRENT_802154_EVT => Concurrent802154(Concurrent802154Event),
    }
}

#[cfg(test)]
mod tests {
    use bt_hci::{FromHciBytes, WriteHci};

    use super::*;
    use crate::wire::{SystemCommand, SystemEvent};

    fn encode<C: SystemCommand>(command: &C) -> ([u8; 64], usize) {
        let mut buffer = [0; 64];
        let mut writer = &mut buffer[..];
        command.params().write_hci(&mut writer).unwrap();
        let len = 64 - writer.len();
        (buffer, len)
    }

    #[test]
    fn system_commands_carry_their_opcode_and_returns() {
        assert_eq!(FusGetState::OPCODE, 0xFC52);
        assert_eq!(encode(&FusGetState::new()).1, 0);
        let state =
            <FusGetState as SystemCommand>::Return::from_hci_bytes_complete(&[0x03]).unwrap();
        assert_eq!(state.error_code, OrUnknown::Known(FusErrorCode::ImgNotAuthentic));
        let unknown =
            <FusGetState as SystemCommand>::Return::from_hci_bytes_complete(&[0x55]).unwrap();
        assert_eq!(unknown.error_code, OrUnknown::Unknown(0x55));

        let (bytes, len) = encode(&ExtpaConfig::new(0x4800_0000, 0x0010, 1, 0));
        assert_eq!(ExtpaConfig::OPCODE, 0xFC72);
        assert_eq!(bytes[..len], [0, 0, 0, 0x48, 0x10, 0, 1, 0]);

        let (bytes, len) = encode(&RadioAllowLowPower::new(FlashIp::Thread, 0));
        assert_eq!(bytes[..len], [1, 0]);

        assert_eq!(ThreadInit::OPCODE, 0xFC67);
        assert_eq!(encode(&ThreadInit::new()).1, 0);
        assert_eq!(Mac802154Init::OPCODE, 0xFC6E);
        assert_eq!(encode(&Mac802154Init::new()).1, 0);
        assert_eq!(ZigbeeInit::OPCODE, 0xFC70);
        assert_eq!(encode(&ZigbeeInit::new()).1, 0);
        assert_eq!(Mac802154DeInit::OPCODE, 0xFC78);
        assert_eq!(encode(&Mac802154DeInit::new()).1, 0);

        let (bytes, len) = encode(&ConcurrentSetMode::new(ConcurrentMode::Thread));
        assert_eq!(ConcurrentSetMode::OPCODE, 0xFC6A);
        assert_eq!(bytes[..len], [1]);

        let (bytes, len) = encode(&FlashEraseActivity::new(EraseActivity::On));
        assert_eq!(bytes[..len], [1]);
        let (bytes, len) = encode(&SetFlashActivityControl::new(FlashActivityControl::Sem7));
        assert_eq!(bytes[..len], [1]);
        assert_eq!(ShciStatus::try_from(0x00), Ok(ShciStatus::Success));
        assert_eq!(ShciStatus::try_from(0xFF), Ok(ShciStatus::FusCommandNotSupported));
        assert!(ShciStatus::try_from(0x02).is_err());

        assert_eq!(ConcurrentGetNextBleEvtTime::OPCODE, 0xFC76);
        assert_eq!(encode(&ConcurrentGetNextBleEvtTime::new()).1, 0);
        let next = <ConcurrentGetNextBleEvtTime as SystemCommand>::Return::from_hci_bytes_complete(
            &0x0102_0304u32.to_le_bytes(),
        )
        .unwrap();
        assert_eq!(next.relative_time, 0x0102_0304);

        assert_eq!(ConcurrentEnableNext802154EvtNotification::OPCODE, 0xFC77);
        assert_eq!(encode(&ConcurrentEnableNext802154EvtNotification::new()).1, 0);

        let lld = LldTestsInit::try_new(&[0x95, 0x04, 0, 0, 0x01, 0x20, 0, 0]).unwrap();
        assert_eq!(LldTestsInit::OPCODE, 0xFC71);
        let (bytes, len) = encode(&lld);
        assert_eq!(bytes[..len], [0x95, 0x04, 0, 0, 0x01, 0x20, 0, 0]);
        assert!(LldTestsInit::try_new(&[0; 256]).is_err());

        let ble_lld = BleLldInit::try_new(&[1, 2, 3, 4]).unwrap();
        assert_eq!(BleLldInit::OPCODE, 0xFC74);
        let (bytes, len) = encode(&ble_lld);
        assert_eq!(bytes[..len], [1, 2, 3, 4]);
        assert!(BleLldInit::try_new(&[0; 256]).is_err());
    }

    #[test]
    fn firmware_upgrades_send_their_addresses_up_to_the_first_omitted() {
        assert_eq!(FusFwUpgrade::OPCODE, 0xFC54);
        assert_eq!(encode(&FusFwUpgrade::try_new(None, None).unwrap()).1, 0);

        let (bytes, len) = encode(&FusFwUpgrade::try_new(Some(0x0808_0000), None).unwrap());
        assert_eq!(bytes[..len], [0x00, 0x00, 0x08, 0x08]);

        let command = FusFwUpgrade::try_from(FusFwUpgradeParams {
            fw_src_add: Some(0x0808_0000),
            fw_dest_add: Some(0x080C_0000),
        })
        .unwrap();
        assert_eq!(
            command,
            FusFwUpgrade::try_new(Some(0x0808_0000), Some(0x080C_0000)).unwrap()
        );
        let (bytes, len) = encode(&command);
        assert_eq!(
            bytes[..len],
            [0x00, 0x00, 0x08, 0x08, 0x00, 0x00, 0x0C, 0x08]
        );

        assert_eq!(
            FusFwUpgrade::try_from(FusFwUpgradeParams {
                fw_src_add: None,
                fw_dest_add: Some(0x080C_0000),
            }),
            Err(crate::wire::OmittedBefore {
                field: "fw_dest_add",
                omitted: "fw_src_add",
            })
        );
    }

    #[test]
    fn user_keys_carry_their_type_size_and_iv() {
        assert_eq!(FusStoreUsrKey::OPCODE, 0xFC58);
        let (bytes, len) = encode(&FusStoreUsrKey::try_new(&[7; 16], UserKeyType::Simple).unwrap());
        assert_eq!(bytes[..2], [1, 16]);
        assert_eq!(bytes[2..len], [7; 16]);

        let iv = [9; 12];
        let command = FusStoreUsrKey::try_new(&[7; 32], UserKeyType::Encrypted { iv }).unwrap();
        let (bytes, len) = encode(&command);
        assert_eq!(len, 2 + 32 + 12);
        assert_eq!(bytes[..2], [3, 32]);
        assert_eq!(bytes[2..34], [7; 32]);
        assert_eq!(bytes[34..len], iv);

        assert!(FusStoreUsrKey::try_new(&[7; 33], UserKeyType::Master).is_err());
        let index =
            <FusStoreUsrKey as SystemCommand>::Return::from_hci_bytes_complete(&[2]).unwrap();
        assert_eq!(index.key_index, 2);
    }

    #[test]
    fn ble_init_is_a_system_command() {
        assert_eq!(BleInit::OPCODE, 0xFC66);
    }

    #[cfg(feature = "fw_1_24_0")]
    #[test]
    fn ble_init_encodes_every_field_in_order() {
        let command = BleInit::from(BleInitParams {
            p_ble_buffer_address: 0,
            ble_buffer_size: 0,
            num_attr_record: 68,
            num_attr_serv: 4,
            attr_value_arr_size: 1344,
            num_of_links: 2,
            extended_packet_length_enable: 1,
            pr_write_list_size: 0x3A,
            mblock_count: 0x79,
            att_mtu: 156,
            peripheral_sca: 500,
            central_sca: 0,
            ls_source: 1,
            max_conn_event_length: 0xFFFF_FFFF,
            hs_startup_time: 0x148,
            viterbi_enable: 1,
            options: 0,
            hw_version: 0,
            max_coc_initiator_nbr: 32,
            min_tx_power: -40,
            max_tx_power: 6,
            rx_model_config: 0,
            max_adv_set_nbr: 2,
            max_adv_data_len: 1650,
            tx_path_compens: 0,
            rx_path_compens: 0,
            ble_core_version: 11,
            options_extension: 0,
            max_add_eatt_bearers: 4,
            extra_data_buffer: 0x2003_0000,
            extra_data_buffer_size: 0x100,
        });
        let (bytes, len) = encode(&command);
        assert_eq!(len, 55);
        assert_eq!(bytes[8..10], 68u16.to_le_bytes());
        assert_eq!(bytes[20..22], 500u16.to_le_bytes());
        assert_eq!(bytes[34], (-40i8) as u8);
        assert_eq!(bytes[46], 4);
        assert_eq!(bytes[47..51], 0x2003_0000u32.to_le_bytes());
        assert_eq!(bytes[51..55], 0x100u32.to_le_bytes());
    }

    #[test]
    fn system_events_decode_after_their_sub_event_code() {
        // The payload of a ready event packet reporting the upgrade service.
        let params = [0x00, 0x92, 0x01];
        assert_eq!(
            ShciEvent::from_system_params(&params),
            Some(Ok(ShciEvent::Ready(ReadyEvent {
                sysevt_ready_rsp: OrUnknown::Known(ReadyResponse::FusFwRunning),
            })))
        );
        assert_eq!(
            ReadyEvent::from_system_params(&params),
            Some(Ok(ReadyEvent {
                sysevt_ready_rsp: OrUnknown::Known(ReadyResponse::FusFwRunning),
            }))
        );
        assert_eq!(
            ShciEvent::from_system_params(&[0x01, 0x92, 0xC8]),
            Some(Ok(ShciEvent::ErrorNotif(ErrorNotifEvent {
                error_code: OrUnknown::Known(SystemError::ZigbeeUnknownCmd),
            })))
        );
        assert_eq!(
            ShciEvent::from_system_params(&[0x01, 0x92, 0x42]),
            Some(Ok(ShciEvent::ErrorNotif(ErrorNotifEvent {
                error_code: OrUnknown::Unknown(0x42),
            })))
        );

        let params = [0x02, 0x92, 0x00, 0x00, 0x03, 0x20, 0x00, 0x10, 0x00, 0x00];
        let Some(Ok(ShciEvent::BleNvmRamUpdate(update))) = ShciEvent::from_system_params(&params)
        else {
            panic!("0x9202 is the BLE NVM RAM update");
        };
        assert_eq!((update.start_address, update.size), (0x2003_0000, 0x1000));

        assert_eq!(
            ShciEvent::from_system_params(&[0x05, 0x92]),
            Some(Ok(ShciEvent::NvmEndWrite(NvmEndWriteEvent {})))
        );
        let params = [0x03, 0x92, 0x00, 0x40, 0x03, 0x20, 0x00, 0x08, 0x00, 0x00];
        assert_eq!(
            ShciEvent::from_system_params(&params),
            Some(Ok(ShciEvent::ThreadNvmRamUpdate(
                ThreadNvmRamUpdateEvent {
                    start_address: 0x2003_4000,
                    size: 0x0800,
                }
            )))
        );
        assert_eq!(
            ShciEvent::from_system_params(&[0x08, 0x92]),
            Some(Ok(ShciEvent::Concurrent802154(Concurrent802154Event {})))
        );
        assert!(ShciEvent::from_system_params(&[0x09, 0x92]).is_none());
        assert!(
            ShciEvent::from_system_params(&[0x00, 0x92])
                .unwrap()
                .is_err()
        );
    }
}
