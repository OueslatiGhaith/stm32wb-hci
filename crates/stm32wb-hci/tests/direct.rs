//! `Direct` calls against stand-ins for the STM32WBA BLE stack functions.

#![allow(non_snake_case, clippy::missing_safety_doc)]

#[cfg(all(
    feature = "direct",
    any(feature = "wba_1_10_0", feature = "wba_1_11_0"),
    feature = "stack-wba-full"
))]
mod wba_latest {
    use std::sync::Mutex;

    use bt_hci::FromHciBytes;
    use bt_hci::cmd::controller_baseband::Reset;
    use bt_hci::cmd::le::{
        LeReadBufferSize, LeSetAdvParams, LeSetAdvParamsParams, LeSetExtScanParams,
        LeSetPeriodicAdvSubeventData,
    };
    use bt_hci::param::{
        AddrKind, AdvHandle, BdAddr, ConnHandle, LePeriodicAdvSubeventData, PhyParams,
        ScanningFilterPolicy, ScanningPhy,
    };
    use stm32wb_hci::aci::gap::{GapGetBondedDevices, GapGetOobData};
    use stm32wb_hci::aci::gatt::{GattAddService, GattReadMultipleCharValue, HandleEntry};
    use stm32wb_hci::aci::general::{AciGetInformation, AciReadConfigData};
    use stm32wb_hci::aci::hal::{HalEadEncryptDecrypt, HalReadConfigData};
    use stm32wb_hci::aci::values::{
        AddressType, EadMode, OobDataType, ReadableConfigDataOffset, ServiceType,
    };
    use stm32wb_hci::direct::{Direct, Error};
    use stm32wb_hci::wire::{AttBearer, OrUnknown, Uuid};

/// The arguments the last stand-in received.
static ARGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
/// Serializes the tests, which share `ARGS`.
static TEST: Mutex<()> = Mutex::new(());

fn record(bytes: &[u8]) {
    ARGS.lock().unwrap().extend_from_slice(bytes);
}

fn take_args() -> Vec<u8> {
    std::mem::take(&mut *ARGS.lock().unwrap())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn HCI_LE_SET_ADVERTISING_PARAMETERS(
    min: u16,
    max: u16,
    kind: u8,
    own: u8,
    peer_kind: u8,
    peer: *const u8,
    map: u8,
    filter: u8,
) -> u8 {
    record(&min.to_le_bytes());
    record(&max.to_le_bytes());
    record(&[kind, own, peer_kind]);
    record(unsafe { core::slice::from_raw_parts(peer, 6) });
    record(&[map, filter]);
    0
}

#[test]
fn core_parameters_are_passed_in_order() {
    let _test = TEST.lock().unwrap();
    let wire = [0x20, 0, 0x40, 0, 0, 0, 1, 1, 2, 3, 4, 5, 6, 7, 0];
    let command =
        LeSetAdvParams::from(LeSetAdvParamsParams::from_hci_bytes_complete(&wire).unwrap());
    unsafe { command.call() }.unwrap();
    assert_eq!(take_args(), wire);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn HCI_LE_READ_BUFFER_SIZE(len: *mut u16, packets: *mut u8) -> u8 {
    unsafe {
        *len = 251;
        *packets = 6;
    }
    0
}

#[test]
fn core_returns_are_decoded() {
    let _test = TEST.lock().unwrap();
    let returned = unsafe { LeReadBufferSize::new().call() }.unwrap();
    assert_eq!({ returned.le_acl_data_packet_length }, 251);
    assert_eq!(returned.total_num_le_acl_data_packets, 6);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn HCI_RESET() -> u8 {
    0x0C
}

#[test]
fn an_error_status_is_returned() {
    let _test = TEST.lock().unwrap();
    match unsafe { Reset::new().call() } {
        Err(Error::Hci(error)) => assert_eq!(error.to_status().into_inner(), 0x0C),
        other => panic!("{other:?}"),
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_HAL_READ_CONFIG_DATA(offset: u8, len: *mut u8, data: *mut u8) -> u8 {
    record(&[offset]);
    unsafe {
        *len = 6;
        core::ptr::copy_nonoverlapping([1, 2, 3, 4, 5, 6].as_ptr(), data, 6);
    }
    0
}

#[test]
fn counted_returns_keep_the_counted_elements() {
    let _test = TEST.lock().unwrap();
    let command = HalReadConfigData::new(ReadableConfigDataOffset::StaticRandomAddress);
    let returned = unsafe { command.call() }.unwrap();
    assert_eq!(take_args(), [0x2E]);
    assert_eq!(returned.data.as_slice(), [1, 2, 3, 4, 5, 6]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_READ_CONFIG_DATA(_offset: u8, len: *mut u8, _data: *mut u8) -> u8 {
    unsafe { *len = 251 };
    0
}

#[test]
fn a_count_beyond_the_capacity_is_invalid() {
    let _test = TEST.lock().unwrap();
    let command = AciReadConfigData::new(ReadableConfigDataOffset::PublicAddress);
    assert_eq!(unsafe { command.call() }.unwrap_err(), Error::Invalid);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_GATT_ADD_SERVICE(
    uuid_type: u8,
    uuid: *const u8,
    service_type: u8,
    max_records: u8,
    handle: *mut u16,
) -> u8 {
    let width = if uuid_type == 1 { 2 } else { 16 };
    record(&[uuid_type]);
    record(unsafe { core::slice::from_raw_parts(uuid, width) });
    record(&[service_type, max_records]);
    unsafe { *handle = 0x0042 };
    0
}

#[test]
fn unions_pass_the_selected_width() {
    let _test = TEST.lock().unwrap();
    let returned =
        unsafe { GattAddService::new(Uuid::Uuid16(0x180D), ServiceType::Primary, 4).call() }
            .unwrap();
    assert_eq!(take_args(), [1, 0x0D, 0x18, 1, 4]);
    assert_eq!(returned.service_handle, 0x0042);

    let uuid = [7; 16];
    unsafe { GattAddService::new(Uuid::Uuid128(uuid), ServiceType::Secondary, 9).call() }.unwrap();
    let mut expected = vec![2];
    expected.extend_from_slice(&uuid);
    expected.extend_from_slice(&[2, 9]);
    assert_eq!(take_args(), expected);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_GAP_GET_OOB_DATA(
    oob_type: u8,
    address_type: *mut u8,
    address: *mut u8,
    len: *mut u8,
    data: *mut u8,
) -> u8 {
    record(&[oob_type]);
    unsafe {
        *address_type = 1;
        core::ptr::copy_nonoverlapping([9, 8, 7, 6, 5, 4].as_ptr(), address, 6);
        *len = 16;
        core::ptr::write_bytes(data, 0xAB, 16);
    }
    0
}

#[test]
fn echoed_parameters_are_returned_in_place() {
    let _test = TEST.lock().unwrap();
    let returned = unsafe { GapGetOobData::new(OobDataType::Random).call() }.unwrap();
    assert_eq!(take_args(), [1]);
    assert_eq!(returned.address.raw(), [9, 8, 7, 6, 5, 4]);
    assert_eq!(returned.oob_data_type, 1);
    assert_eq!(returned.oob_data_len, 16);
    assert_eq!(returned.oob_data, [0xAB; 16]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn HCI_LE_SET_EXTENDED_SCAN_PARAMETERS(
    own: u8,
    filter: u8,
    phys: u8,
    sets: *const u8,
) -> u8 {
    record(&[own, filter, phys]);
    record(unsafe { core::slice::from_raw_parts(sets, phys.count_ones() as usize * 5) });
    0
}

#[test]
fn bt_hci_extended_scans_pass_one_set_per_phy() {
    let _test = TEST.lock().unwrap();
    let one_m = ScanningPhy::from_hci_bytes_complete(&[1, 0x10, 0, 0x08, 0]).unwrap();
    let coded = ScanningPhy::from_hci_bytes_complete(&[0, 0x20, 0, 0x18, 0]).unwrap();
    let command = LeSetExtScanParams::new(
        AddrKind::RANDOM,
        ScanningFilterPolicy::BasicUnfiltered,
        PhyParams {
            le_1m_phy: Some(one_m),
            le_2m_phy: None,
            le_coded_phy: Some(coded),
        },
    );
    unsafe { command.call() }.unwrap();
    assert_eq!(
        take_args(),
        [1, 0, 0b101, 1, 0x10, 0, 0x08, 0, 0, 0x20, 0, 0x18, 0]
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn HCI_LE_SET_PERIODIC_ADVERTISING_SUBEVENT_DATA(
    adv_handle: u8,
    num_subevents: u8,
    subevent_param: *const u8,
) -> u8 {
    record(&[adv_handle, num_subevents]);
    let mut offset = 0usize;
    for _ in 0..num_subevents {
        let header = unsafe { core::slice::from_raw_parts(subevent_param.add(offset), 4) };
        let data_len = usize::from(header[3]);
        record(unsafe { core::slice::from_raw_parts(subevent_param.add(offset), 4 + data_len) });
        offset += 4 + data_len;
    }
    0
}

#[test]
fn periodic_advertising_subevent_data_passes_variable_entries() {
    let _test = TEST.lock().unwrap();
    let subevents = [
        LePeriodicAdvSubeventData {
            subevent: 1,
            response_slot_start: 2,
            response_slot_count: 3,
            subevent_data: &[0xAA, 0xBB],
        },
        LePeriodicAdvSubeventData {
            subevent: 4,
            response_slot_start: 0,
            response_slot_count: 1,
            subevent_data: &[],
        },
    ];
    let command = LeSetPeriodicAdvSubeventData::new(AdvHandle::new(0x02), &subevents);
    let returned = unsafe { command.call() }.unwrap();
    assert_eq!(returned, AdvHandle::new(0x02));
    assert_eq!(
        take_args(),
        [0x02, 2, 1, 2, 3, 2, 0xAA, 0xBB, 4, 0, 1, 0]
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_HAL_EAD_ENCRYPT_DECRYPT(
    mode: u8,
    key: *const u8,
    iv: *const u8,
    in_len: u16,
    in_data: *const u8,
    out_len: *mut u16,
    out_data: *mut u8,
) -> u8 {
    record(&[mode]);
    record(unsafe { core::slice::from_raw_parts(key, 16) });
    record(unsafe { core::slice::from_raw_parts(iv, 8) });
    record(&in_len.to_le_bytes());
    let input = unsafe { core::slice::from_raw_parts(in_data, usize::from(in_len)) };
    record(input);
    unsafe {
        *out_len = in_len;
        for (index, &byte) in input.iter().enumerate() {
            *out_data.add(index) = byte ^ 0xFF;
        }
    }
    0
}

#[test]
fn byte_slices_and_arrays_pass_without_command_buffers() {
    let _test = TEST.lock().unwrap();
    let key = [0x11; 16];
    let iv = [0x22; 8];
    let payload = [0x01, 0x02, 0x03, 0x04];
    let command = HalEadEncryptDecrypt::try_new(EadMode::Encrypt, key, iv, &payload).unwrap();
    let returned = unsafe { command.call() }.unwrap();
    assert_eq!(returned.out_data.as_slice(), [0xFE, 0xFD, 0xFC, 0xFB]);
    let mut expected = vec![0];
    expected.extend_from_slice(&key);
    expected.extend_from_slice(&iv);
    expected.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    expected.extend_from_slice(&payload);
    assert_eq!(take_args(), expected);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_GAP_GET_BONDED_DEVICES(
    num_addresses: *mut u8,
    entries: *mut u8,
) -> u8 {
    let raw: [u8; 14] = [
        0, 1, 2, 3, 4, 5, 6, // public address
        1, 9, 8, 7, 6, 5, 4, // random address
    ];
    unsafe {
        *num_addresses = 2;
        core::ptr::copy_nonoverlapping(raw.as_ptr(), entries, raw.len());
    }
    0
}

#[test]
fn counted_struct_returns_decode_directly_into_bounded_array() {
    let _test = TEST.lock().unwrap();
    let returned = unsafe { GapGetBondedDevices::new().call() }.unwrap();
    assert_eq!(returned.bonded_device_entry.len(), 2);
    assert_eq!(
        returned.bonded_device_entry[0].address_type,
        OrUnknown::Known(AddressType::Public)
    );
    assert_eq!(
        returned.bonded_device_entry[0].address,
        BdAddr::new([1, 2, 3, 4, 5, 6])
    );
    assert_eq!(
        returned.bonded_device_entry[1].address_type,
        OrUnknown::Known(AddressType::Random)
    );
    assert_eq!(
        returned.bonded_device_entry[1].address,
        BdAddr::new([9, 8, 7, 6, 5, 4])
    );
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_GET_INFORMATION(
    version: *mut u32,
    options: *mut u8,
    debug_info: *mut u32,
) -> u8 {
    unsafe {
        *version.add(0) = 0x0102_0304;
        *version.add(1) = 0x0506_0708;
        *options = 0x01;
        *debug_info.add(0) = 10;
        *debug_info.add(1) = 20;
        *debug_info.add(2) = 30;
    }
    0
}

#[test]
fn fixed_wide_scalar_array_returns_write_directly() {
    let _test = TEST.lock().unwrap();
    let returned = unsafe { AciGetInformation::new().call() }.unwrap();
    assert_eq!(returned.version, [0x0102_0304, 0x0506_0708]);
    assert_eq!(returned.options.to_raw(), 0x01);
    assert_eq!(returned.debug_info, [10, 20, 30]);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn ACI_GATT_READ_MULTIPLE_CHAR_VALUE(
    conn_handle: u16,
    num_handles: u8,
    entries: *const u8,
) -> u8 {
    record(&conn_handle.to_le_bytes());
    record(&[num_handles]);
    record(unsafe { core::slice::from_raw_parts(entries, usize::from(num_handles) * 2) });
    0
}

#[test]
fn counted_struct_slices_encode_into_packed_bytes() {
    let _test = TEST.lock().unwrap();
    let handles = [
        HandleEntry { handle: 0x0010 },
        HandleEntry { handle: 0x0025 },
    ];
    let command = GattReadMultipleCharValue::try_new(
        AttBearer::unenhanced(ConnHandle::new(0x0001)),
        &handles,
    )
    .unwrap();
    unsafe { command.call() }.unwrap();
    assert_eq!(take_args(), [0x01, 0x00, 2, 0x10, 0x00, 0x25, 0x00]);
}
}

#[cfg(all(feature = "direct", feature = "wba_1_3_1", feature = "stack-wba-full"))]
mod wba_1_3_1 {
    use std::sync::Mutex;

    use bt_hci::FromHciBytes;
    use bt_hci::cmd::controller_baseband::Reset;
    use bt_hci::cmd::le::LeSetExtScanParams;
    use bt_hci::param::{AddrKind, PhyParams, ScanningFilterPolicy, ScanningPhy};
    use stm32wb_hci::direct::Direct;

    static ARGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    static TEST: Mutex<()> = Mutex::new(());

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hci_reset() -> u8 {
        ARGS.lock().unwrap().push(0xAA);
        0
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn hci_le_set_extended_scan_parameters(
        own: u8,
        filter: u8,
        phys: u8,
        sets: *const u8,
    ) -> u8 {
        let mut args = ARGS.lock().unwrap();
        args.extend_from_slice(&[own, filter, phys]);
        args.extend_from_slice(unsafe {
            core::slice::from_raw_parts(sets, phys.count_ones() as usize * 5)
        });
        0
    }

    #[test]
    fn pre_1_4_targets_link_against_lowercase_symbols() {
        let _test = TEST.lock().unwrap();
        ARGS.lock().unwrap().clear();
        unsafe { Reset::new().call() }.unwrap();
        assert_eq!(std::mem::take(&mut *ARGS.lock().unwrap()), [0xAA]);

        let one_m = ScanningPhy::from_hci_bytes_complete(&[1, 0x10, 0, 0x08, 0]).unwrap();
        let command = LeSetExtScanParams::new(
            AddrKind::PUBLIC,
            ScanningFilterPolicy::BasicUnfiltered,
            PhyParams {
                le_1m_phy: Some(one_m),
                le_2m_phy: None,
                le_coded_phy: None,
            },
        );
        unsafe { command.call() }.unwrap();
        assert_eq!(
            std::mem::take(&mut *ARGS.lock().unwrap()),
            [0, 0, 0b001, 1, 0x10, 0, 0x08, 0]
        );
    }
}
