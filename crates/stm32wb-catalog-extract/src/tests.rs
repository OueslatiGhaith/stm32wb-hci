//! C analysis tests over small fixtures written in the generated-code idiom.

use std::collections::BTreeMap;
use std::fs;
use std::sync::Mutex;

use clang::{Clang, Index};
use stm32wb_catalog::{CommandScope, Completion, Domain, DomainKind, EventScope, Layout};

use crate::c::{self, Shim};
use crate::{commands, declared, events, shci, snapshot};

/// libclang allows one `Clang` instance per process at a time.
static CLANG: Mutex<()> = Mutex::new(());

const PRELUDE: &str = r#"
#include <stdint.h>
#define BLE_CMD_MAX_PARAM_LEN 255
#define BLE_EVT_MAX_PARAM_LEN 255
#define __PACKED_STRUCT struct __attribute__((packed))
#define __PACKED_UNION union __attribute__((packed))
typedef uint8_t tBleStatus;
struct hci_request { uint16_t ogf; uint16_t ocf; int event; void *cparam; int clen; void *rparam; int rlen; };
int hci_send_req(struct hci_request *r, uint8_t async);
void *Osal_MemCpy(void *d, const void *s, unsigned int n);
void *Osal_MemSet(void *p, int v, unsigned int n);
"#;

/// Parse a fixture and run `analyze` on it with a fresh libclang instance.
fn with_fixture<T>(source: &str, analyze: impl FnOnce(&clang::TranslationUnit<'_>) -> T) -> T {
    let _guard = CLANG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let clang = Clang::new().expect("libclang is available");
    let index = Index::new(&clang, false, false);
    let shim = Shim::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("fixture.c");
    fs::write(&path, format!("{PRELUDE}{source}")).unwrap();
    let unit = c::parse(&index, &path, &shim, &[]).unwrap();
    analyze(&unit)
}

fn command_fixture(source: &str) -> Result<Vec<commands::ExtractedCommand>, String> {
    with_fixture(source, |unit| {
        commands::extract(unit, &c::records(unit), CommandScope::Vendor)
            .map_err(|error| format!("{error:#}"))
    })
}

fn fields(layout: &Layout) -> Vec<String> {
    match layout {
        Layout::Fields(fields) => fields.iter().map(ToString::to_string).collect(),
        Layout::Unresolved(reason) => panic!("unresolved: {reason}"),
    }
}

const SET_NAME: &str = r#"
typedef __PACKED_STRUCT { uint8_t Mode; uint8_t Name_Length; uint8_t Name[BLE_CMD_MAX_PARAM_LEN - 2]; } aci_set_name_cp0;
typedef __PACKED_STRUCT { uint16_t Interval; } aci_set_name_cp1;
tBleStatus aci_set_name(uint8_t Mode, uint8_t Name_Length, const uint8_t *Name, uint16_t Interval)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_set_name_cp0 *cp0 = (aci_set_name_cp0*)(cmd_buffer);
  aci_set_name_cp1 *cp1 = (aci_set_name_cp1*)(cmd_buffer + 2 + Name_Length * (sizeof(uint8_t)));
  tBleStatus status = 0;
  int index_input = 0;
  cp0->Mode = Mode;
  index_input += 1;
  cp0->Name_Length = Name_Length;
  index_input += 1;
  {
    Osal_MemCpy((void*)&cp0->Name, (const void*)Name, Name_Length);
    index_input += Name_Length;
    {
      cp1->Interval = Interval;
    }
    index_input += 2;
  }
  Osal_MemSet(&rq, 0, sizeof(rq));
  rq.ogf = 0x3f;
  rq.ocf = 0x083;
  rq.event = 0x0F;
  rq.cparam = cmd_buffer;
  rq.clen = index_input;
  rq.rparam = &status;
  rq.rlen = 1;
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  return status;
}
"#;

#[test]
fn commands_follow_buffer_writes_and_counts() {
    let commands = command_fixture(SET_NAME).unwrap();
    let [command] = &commands[..] else {
        panic!("one command expected");
    };
    assert_eq!(command.opcode, 0xFC83);
    assert_eq!(command.completion, Completion::CommandStatus);
    assert_eq!(command.returns, None);
    assert_eq!(
        fields(&command.params),
        [
            "Mode: u8",
            "Name_Length: u8",
            "Name: [u8; Name_Length] (capacity 253)",
            "Interval: u16",
        ]
    );
    assert_eq!(
        command.proven_counts,
        [("Name_Length".to_owned(), "Name".to_owned(), true)]
    );

    // v1.25.0 renames index_input to in_offset and passes it through rq.clen.
    let renamed = SET_NAME.replace("index_input", "in_offset");
    let commands = command_fixture(&renamed).unwrap();
    assert_eq!(fields(&commands[0].params), fields(&command.params));

    // Increments to a variable other than rq.clen are not trusted.
    let mismatched = SET_NAME.replace("rq.clen = index_input;", "rq.clen = 0;");
    let commands = command_fixture(&mismatched).unwrap();
    assert!(
        matches!(&commands[0].params, Layout::Unresolved(reason) if reason.contains("increment"))
    );
}

#[test]
fn mismatched_size_increments_leave_the_layout_unresolved() {
    let wrong = SET_NAME.replace(
        "cp0->Mode = Mode;\n  index_input += 1;",
        "cp0->Mode = Mode;\n  index_input += 2;",
    );
    let commands = command_fixture(&wrong).unwrap();
    assert!(matches!(&commands[0].params, Layout::Unresolved(reason) if reason.contains("Mode")));

    let reordered = SET_NAME.replace(
        "cp0->Mode = Mode;\n  index_input += 1;\n  cp0->Name_Length = Name_Length;\n  index_input += 1;",
        "cp0->Name_Length = Name_Length;\n  index_input += 1;\n  cp0->Mode = Mode;\n  index_input += 1;",
    );
    let commands = command_fixture(&reordered).unwrap();
    assert!(matches!(&commands[0].params, Layout::Unresolved(reason) if reason.contains("order")));
}

#[test]
fn identity_failures_are_fatal() {
    let error = command_fixture(&SET_NAME.replace("rq.ocf = 0x083;", "")).unwrap_err();
    assert!(error.contains("rq.ocf"), "{error}");
    let error =
        command_fixture(&SET_NAME.replace("rq.event = 0x0F;", "rq.event = 0x3E;")).unwrap_err();
    assert!(error.contains("rq.event"), "{error}");
    let error = command_fixture(&SET_NAME.replace("rq.ogf = 0x3f;", "rq.ogf = 0x08;")).unwrap_err();
    assert!(error.contains("OGF"), "{error}");
}

#[test]
fn unions_follow_switches_and_conditionals() {
    let source = r#"
typedef __PACKED_UNION { uint16_t Uuid_16; uint8_t Uuid_128[16]; } Uuid_t;
typedef __PACKED_STRUCT { uint8_t Uuid_Type; Uuid_t Uuid; } aci_add_cp0;
typedef __PACKED_STRUCT { uint8_t Records; } aci_add_cp1;
typedef __PACKED_STRUCT { uint8_t Status; uint16_t Handle; } aci_add_rp0;
tBleStatus aci_add(uint8_t Uuid_Type, const Uuid_t *Uuid, uint8_t Records, uint16_t *Handle)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_add_cp0 *cp0 = (aci_add_cp0*)(cmd_buffer);
  aci_add_cp1 *cp1 = (aci_add_cp1*)(cmd_buffer + 1 + (Uuid_Type == 1 ? 2 : (Uuid_Type == 2 ? 16 : 0)));
  aci_add_rp0 resp;
  int index_input = 0;
  cp0->Uuid_Type = Uuid_Type;
  index_input += 1;
  {
    uint8_t size;
    switch (Uuid_Type)
    {
      case 1: size = 2; break;
      case 2: size = 16; break;
      default: return 0x47;
    }
    Osal_MemCpy((void*)&cp0->Uuid, (const void*)Uuid, size);
    index_input += size;
    {
      cp1->Records = Records;
    }
    index_input += 1;
  }
  rq.ogf = 0x3f;
  rq.ocf = 0x102;
  rq.rparam = &resp;
  rq.rlen = sizeof(resp);
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  *Handle = resp.Handle;
  return 0;
}

typedef __PACKED_STRUCT { uint8_t Include_Type; Uuid_t Include; } aci_include_cp0;
tBleStatus aci_include(uint8_t Include_Type, const Uuid_t *Include)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_include_cp0 *cp0 = (aci_include_cp0*)(cmd_buffer);
  tBleStatus status = 0;
  int index_input = 0;
  int uuid_size = (Include_Type == 2) ? 16 : 2;
  cp0->Include_Type = Include_Type;
  index_input += 1;
  Osal_MemCpy((void*)&cp0->Include, (const void*)Include, uuid_size);
  index_input += uuid_size;
  rq.ogf = 0x3f;
  rq.ocf = 0x103;
  rq.rparam = &status;
  rq.rlen = 1;
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  return status;
}
"#;
    let commands = command_fixture(source).unwrap();
    assert_eq!(
        fields(&commands[0].params),
        [
            "Uuid_Type: u8",
            "Uuid: union(Uuid_Type) { 1 => 2, 2 => 16 }",
            "Records: u8",
        ]
    );
    assert_eq!(
        fields(commands[0].returns.as_ref().unwrap()),
        ["Status: u8", "Handle: u16"]
    );
    assert_eq!(
        fields(&commands[1].params),
        [
            "Include_Type: u8",
            "Include: union(Include_Type) { 2 => 16, _ => 2 }"
        ]
    );
    assert_eq!(
        fields(commands[1].returns.as_ref().unwrap()),
        ["Status: u8"]
    );
}

/// What the structures alone give for each command of a fixture, compared
/// with its code.
fn declared_fixture(source: &str) -> Vec<Result<Result<usize, String>, String>> {
    with_fixture(source, |unit| {
        let records = c::records(unit);
        commands::extract(unit, &records, CommandScope::Vendor)
            .unwrap()
            .iter()
            .map(|command| {
                snapshot::compare_declared(command, &records).map_err(|error| format!("{error:#}"))
            })
            .collect()
    })
}

#[test]
fn structures_alone_reproduce_what_the_code_proves() {
    // Parameters split at a variable buffer, and no return parameters.
    assert_eq!(declared_fixture(SET_NAME), [Ok(Ok(1))]);

    // Return parameters from `_rp0`, and a lone Status where there is none.
    let source = r#"
typedef __PACKED_STRUCT { uint8_t Offset; } aci_read_cp0;
typedef __PACKED_STRUCT { uint8_t Status; uint16_t Handle; } aci_read_rp0;
tBleStatus aci_read(uint8_t Offset, uint16_t *Handle)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_read_cp0 *cp0 = (aci_read_cp0*)(cmd_buffer);
  aci_read_rp0 resp;
  int index_input = 0;
  cp0->Offset = Offset;
  index_input += 1;
  rq.ogf = 0x3f;
  rq.ocf = 0x00d;
  rq.rparam = &resp;
  rq.rlen = sizeof(resp);
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  *Handle = resp.Handle;
  return 0;
}

tBleStatus aci_reset(void)
{
  struct hci_request rq;
  tBleStatus status = 0;
  rq.ogf = 0x3f;
  rq.ocf = 0x00e;
  rq.rparam = &status;
  rq.rlen = 1;
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  return status;
}
"#;
    assert_eq!(declared_fixture(source), [Ok(Ok(2)), Ok(Ok(2))]);

    // A union has no selector without code.
    let source = r#"
typedef __PACKED_UNION { uint16_t Uuid_16; uint8_t Uuid_128[16]; } Uuid_t;
typedef __PACKED_STRUCT { uint8_t Uuid_Type; Uuid_t Uuid; } aci_find_cp0;
tBleStatus aci_find(uint8_t Uuid_Type, const Uuid_t *Uuid)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_find_cp0 *cp0 = (aci_find_cp0*)(cmd_buffer);
  tBleStatus status = 0;
  int index_input = 0;
  int uuid_size = (Uuid_Type == 2) ? 16 : 2;
  cp0->Uuid_Type = Uuid_Type;
  index_input += 1;
  Osal_MemCpy((void*)&cp0->Uuid, (const void*)Uuid, uuid_size);
  index_input += uuid_size;
  rq.ogf = 0x3f;
  rq.ocf = 0x00f;
  rq.event = 0x0F;
  rq.rparam = &status;
  rq.rlen = 1;
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  return status;
}
"#;
    let [Ok(Err(reason))] = &declared_fixture(source)[..] else {
        panic!("a union is reported");
    };
    assert!(
        reason.contains("Uuid_t is a union without a selector"),
        "{reason}"
    );

    // A wrapper counting in bytes what its structure declares in elements.
    let source = r#"
typedef __PACKED_STRUCT { uint8_t Handle; uint16_t Duration; } Entry_t;
typedef __PACKED_STRUCT { uint8_t Count; Entry_t Entry[(BLE_CMD_MAX_PARAM_LEN - 1)/sizeof(Entry_t)]; } aci_sets_cp0;
tBleStatus aci_sets(uint8_t Count, const Entry_t *Entry)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_sets_cp0 *cp0 = (aci_sets_cp0*)(cmd_buffer);
  tBleStatus status = 0;
  int index_input = 0;
  cp0->Count = Count;
  index_input += 1;
  Osal_MemCpy((void*)&cp0->Entry, (const void*)Entry, Count);
  index_input += Count;
  rq.ogf = 0x3f;
  rq.ocf = 0x00e;
  rq.event = 0x0F;
  rq.rparam = &status;
  rq.rlen = 1;
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  return status;
}
"#;
    let [Ok(Err(reason))] = &declared_fixture(source)[..] else {
        panic!("a byte count is reported");
    };
    assert!(reason.contains("counts Entry in bytes"), "{reason}");

    // Any other disagreement means the rule misreads the structures.
    let reordered = SET_NAME
        .replace(
            "uint8_t Mode; uint8_t Name_Length;",
            "uint8_t Name_Length; uint8_t Mode;",
        )
        .replace(
            "cp0->Mode = Mode;\n  index_input += 1;\n  cp0->Name_Length = Name_Length;\n  index_input += 1;",
            "cp0->Name_Length = Name_Length;\n  index_input += 1;\n  cp0->Mode = Mode;\n  index_input += 1;",
        );
    let [Err(error)] = &declared_fixture(&reordered)[..] else {
        panic!("a contradiction is an error");
    };
    assert!(
        error.contains("aci_set_name: its params contradict the rule"),
        "{error}"
    );
}

#[test]
fn returns_trace_counts_through_output_parameters() {
    let source = r#"
typedef __PACKED_STRUCT { uint8_t Handle; uint16_t Duration; } Entry_t;
typedef __PACKED_STRUCT { uint8_t Offset; } aci_read_cp0;
typedef __PACKED_STRUCT { uint8_t Status; uint8_t Data_Length; uint8_t Data[(BLE_EVT_MAX_PARAM_LEN - 3) - 2]; } aci_read_rp0;
tBleStatus aci_read(uint8_t Offset, uint8_t *Data_Length, uint8_t *Data)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_read_cp0 *cp0 = (aci_read_cp0*)(cmd_buffer);
  aci_read_rp0 resp;
  int index_input = 0;
  cp0->Offset = Offset;
  index_input += 1;
  rq.ogf = 0x3f;
  rq.ocf = 0x00d;
  rq.rparam = &resp;
  rq.rlen = sizeof(resp);
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  if (resp.Status)
    return resp.Status;
  *Data_Length = resp.Data_Length;
  Osal_MemCpy((void*)Data, (const void*)resp.Data, *Data_Length);
  return 0;
}

typedef __PACKED_STRUCT { uint8_t Count; Entry_t Entry[(BLE_CMD_MAX_PARAM_LEN - 1)/sizeof(Entry_t)]; } aci_sets_cp0;
tBleStatus aci_sets(uint8_t Count, const Entry_t *Entry)
{
  struct hci_request rq;
  uint8_t cmd_buffer[BLE_CMD_MAX_PARAM_LEN];
  aci_sets_cp0 *cp0 = (aci_sets_cp0*)(cmd_buffer);
  tBleStatus status = 0;
  int index_input = 0;
  cp0->Count = Count;
  index_input += 1;
  Osal_MemCpy((void*)&cp0->Entry, (const void*)Entry, Count * (sizeof(Entry_t)));
  index_input += Count * (sizeof(Entry_t));
  rq.ogf = 0x3f;
  rq.ocf = 0x00e;
  rq.rparam = &status;
  rq.rlen = 1;
  if (hci_send_req(&rq, 0) < 0)
    return 0xFF;
  return status;
}
"#;
    let commands = command_fixture(source).unwrap();
    assert_eq!(
        fields(commands[0].returns.as_ref().unwrap()),
        [
            "Status: u8",
            "Data_Length: u8",
            "Data: [u8; Data_Length] (capacity 250)"
        ]
    );
    assert_eq!(
        fields(&commands[1].params),
        ["Count: u8", "Entry: [Entry_t; Count] (capacity 84)"]
    );
    assert_eq!(commands[1].structs.keys().collect::<Vec<_>>(), ["Entry_t"]);
}

#[test]
fn events_are_read_through_trivial_process_functions() {
    let source = r#"
typedef struct { uint16_t evt_code; void (*process)(const uint8_t *in); } hci_event_table_t;
typedef __PACKED_STRUCT { uint16_t Connection_Handle; uint16_t Data_Length; uint8_t Data[(BLE_EVT_MAX_PARAM_LEN - 2) - 4]; } aci_modified_event_rp0;
typedef __PACKED_STRUCT { uint8_t Kind; const uint8_t *Data; } Report_t;
typedef __PACKED_STRUCT { uint8_t Num; Report_t Report[1]; } hci_report_event_rp0;
void aci_modified_event(uint16_t Connection_Handle, uint16_t Data_Length, const uint8_t *Data);
void aci_ready_event(void);
void hci_report_event(uint8_t Num, const Report_t *Report);
static void aci_modified_event_process(const uint8_t *in);
static void aci_ready_event_process(const uint8_t *in);
static void hci_report_event_process(const uint8_t *in);
const hci_event_table_t hci_event_table[1] = { { 0x0005U, hci_report_event_process } };
const hci_event_table_t hci_le_event_table[0] = { };
const hci_event_table_t hci_vs_event_table[2] =
{
  { 0x0C01U, aci_modified_event_process },
  { 0x0400U, aci_ready_event_process },
};
static void aci_modified_event_process(const uint8_t *in)
{
  aci_modified_event_rp0 *rp0 = (void*)in;
  aci_modified_event(rp0->Connection_Handle, rp0->Data_Length, rp0->Data);
}
static void aci_ready_event_process(const uint8_t *in)
{
  aci_ready_event();
}
static void hci_report_event_process(const uint8_t *in)
{
  hci_report_event_rp0 *rp0 = (void*)in;
  Report_t Report[1];
  int i;
  for (i = 0; i < rp0->Num; i++) { hci_report_event(1, Report); }
}
"#;
    let events = with_fixture(source, |unit| events::extract(unit, &c::records(unit))).unwrap();
    let by_code = events
        .iter()
        .map(|event| ((event.scope, event.code), event))
        .collect::<BTreeMap<_, _>>();
    let modified = by_code[&(EventScope::Vendor, 0x0C01)];
    assert_eq!(modified.name, "aci_modified_event");
    assert_eq!(
        fields(&modified.payload),
        [
            "Connection_Handle: u16",
            "Data_Length: u16",
            "Data: [u8; Data_Length] (capacity 249)",
        ]
    );
    assert!(fields(&by_code[&(EventScope::Vendor, 0x0400)].payload).is_empty());
    assert!(matches!(
        &by_code[&(EventScope::Standard, 0x0005)].payload,
        Layout::Unresolved(reason) if reason.contains("procedurally")
    ));
}

#[test]
fn shci_payloads_require_adjacent_documentation() {
    let source = r#"
typedef enum { READY = 0x9200, END_WRITE, END_ERASE, UPDATE } SHCI_SUB_EVT_CODE_t;
typedef enum { RUNNING = 0 } Kind_t;
/**
 * READY
 * The coprocessor is ready.
 */
typedef __PACKED_STRUCT { Kind_t kind; } Ready_t;
/**
 * UPDATE
 * A section was updated.
 */
typedef __PACKED_STRUCT { uint32_t StartAddress; uint32_t Size; } Update_t;
/**
 * END_WRITE
 * Writing finished.
 */
/**
 * END_ERASE
 * Erasing finished.
 */

/* SYSTEM COMMAND */
typedef __PACKED_STRUCT { uint32_t MetaData[3]; } Header_t;
"#;
    let events = with_fixture(source, |unit| shci::extract(unit, &c::records(unit))).unwrap();
    let payloads = events
        .iter()
        .map(|event| (event.name.as_str(), &event.payload))
        .collect::<BTreeMap<_, _>>();
    assert!(matches!(payloads["READY"], Layout::Unresolved(reason) if reason.contains("enum")));
    assert_eq!(
        fields(payloads["UPDATE"]),
        ["StartAddress: u32", "Size: u32"]
    );
    assert!(matches!(payloads["END_WRITE"], Layout::Unresolved(_)));
    // END_ERASE's comment is separated from Header_t and must not document it.
    assert!(matches!(payloads["END_ERASE"], Layout::Unresolved(_)));
    assert_eq!(
        events
            .iter()
            .find(|event| event.name == "UPDATE")
            .unwrap()
            .code,
        0x9203
    );
}

#[test]
fn shci_commands_follow_their_wrappers() {
    let source = r#"
typedef __PACKED_STRUCT { uint8_t evtcode; uint8_t plen; uint8_t numcmd; uint16_t cmdcode; uint8_t payload[8]; } TL_CcEvt_t;
typedef struct { struct { struct { uint8_t payload[16]; } evt; } evtserial; } TL_EvtPacket_t;
void shci_send(uint16_t opcode, uint8_t length, uint8_t *parameters, TL_EvtPacket_t *response);
void *memcpy(void *destination, const void *source, unsigned int length);
#define OPCODE(ocf) ((0x3F << 10) + (ocf))
#define RESULT(index) (((TL_CcEvt_t *)(response->evtserial.evt.payload))->payload[index])
typedef enum { SHCI_Success = 0 } SHCI_CmdStatus_t;
typedef __PACKED_STRUCT { uint8_t *Buffer; uint16_t Size; } Init_Param_t;
typedef __PACKED_STRUCT { uint32_t port; uint8_t pin; } Pa_Param_t;
typedef __PACKED_STRUCT { uint32_t relative_time; } Time_Param_t;

uint8_t GetState(uint8_t *p_error_code) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    shci_send(OPCODE(0x52), 0, 0, response);
    if (p_error_code != 0) { *p_error_code = (uint8_t)RESULT(1); }
    return RESULT(0);
}
SHCI_CmdStatus_t Init(Init_Param_t *pParam) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    shci_send(OPCODE(0x66), sizeof(Init_Param_t), (uint8_t *)pParam, response);
    return (SHCI_CmdStatus_t)RESULT(0);
}
SHCI_CmdStatus_t Load(uint8_t key_index, uint8_t flag) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    buffer[0] = key_index;
    buffer[1] = (uint8_t)flag;
    shci_send(OPCODE(0x59), 2, buffer, response);
    return (SHCI_CmdStatus_t)RESULT(0);
}
SHCI_CmdStatus_t Pa(uint32_t port, uint8_t pin) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    ((Pa_Param_t *)buffer)->port = port;
    ((Pa_Param_t *)buffer)->pin = pin;
    shci_send(OPCODE(0x72), 5, buffer, response);
    return (SHCI_CmdStatus_t)RESULT(0);
}
SHCI_CmdStatus_t Time(Time_Param_t *pParam) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    shci_send(OPCODE(0x76), 0, 0, response);
    memcpy(&pParam->relative_time, &RESULT(1), sizeof(pParam->relative_time));
    return (SHCI_CmdStatus_t)RESULT(0);
}
SHCI_CmdStatus_t Upgrade(uint32_t address) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    uint8_t length = 0;
    if (address != 0) { *(uint32_t *)buffer = address; length = 4; }
    shci_send(OPCODE(0x54), length, buffer, response);
    return (SHCI_CmdStatus_t)RESULT(0);
}
SHCI_CmdStatus_t Gap(uint8_t value) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    buffer[1] = value;
    shci_send(OPCODE(0x60), 2, buffer, response);
    return (SHCI_CmdStatus_t)RESULT(0);
}
SHCI_CmdStatus_t Twice(uint8_t *p_first, uint8_t *p_second) {
    uint8_t buffer[16]; TL_EvtPacket_t *response = (TL_EvtPacket_t *)buffer;
    shci_send(OPCODE(0x61), 0, 0, response);
    *p_first = (uint8_t)RESULT(1);
    *p_second = (uint8_t)RESULT(1);
    return (SHCI_CmdStatus_t)RESULT(0);
}
uint32_t LocalInformation(void) { return 0; }
"#;
    let commands = with_fixture(source, |unit| {
        shci::commands(unit, &c::records(unit), &shci::HeaderDomains::new())
    })
    .unwrap();
    let by_name = commands
        .iter()
        .map(|command| (command.name.as_str(), command))
        .collect::<BTreeMap<_, _>>();
    assert!(!by_name.contains_key("LocalInformation"));
    assert!(
        commands
            .iter()
            .all(|command| command.scope == CommandScope::System
                && command.completion == Completion::CommandComplete)
    );
    assert_eq!(by_name["GetState"].opcode, 0xFC52);
    assert!(fields(&by_name["GetState"].params).is_empty());
    assert_eq!(
        fields(by_name["GetState"].returns.as_ref().unwrap()),
        ["state: u8", "error_code: u8"]
    );
    // Pointers in parameter structures are 32-bit addresses.
    assert_eq!(
        fields(&by_name["Init"].params),
        ["Buffer: u32", "Size: u16"]
    );
    assert_eq!(
        fields(&by_name["Load"].params),
        ["key_index: u8", "flag: u8"]
    );
    assert_eq!(fields(&by_name["Pa"].params), ["port: u32", "pin: u8"]);
    assert_eq!(
        fields(by_name["Time"].returns.as_ref().unwrap()),
        ["Status: u8", "relative_time: u32"]
    );
    assert!(matches!(
        &by_name["Upgrade"].params,
        Layout::Unresolved(reason) if reason.contains("run time")
    ));
    assert!(matches!(
        &by_name["Gap"].params,
        Layout::Unresolved(reason) if reason.contains("written at [1]")
    ));
    assert!(matches!(
        by_name["Twice"].returns.as_ref().unwrap(),
        Layout::Unresolved(reason) if reason.contains("payload[1] is stored more than once")
    ));
}

#[test]
fn shci_header_domains_reads_defines_anonymous_enums_and_comments() {
    let source = r#"
#include <stdint.h>

typedef struct __attribute__((packed)) {
  /**
   * ExtendedPacketLengthEnable
   *    - Disable: 0
   *    - Enable: 1
   */
  uint8_t ExtendedPacketLengthEnable;
  /**
   * CentralSca
   * Possible values:
   *    - 251 ppm to 500 ppm: 0
   *    - 0 ppm to 20 ppm: 7
   */
  uint8_t CentralSca;
  /**
   * ViterbiEnable
   *    - 0: Enable
   *    - 1: Disable
   */
  uint8_t ViterbiEnable;
  uint8_t Options;
  uint8_t Options_extension;
  uint8_t LsSource;
  uint8_t rx_model_config;
  uint8_t ble_core_version;
} SHCI_C2_Ble_Init_Cmd_Param_t;

#define SHCI_C2_BLE_INIT_OPTIONS_LL_ONLY      (1<<0)
#define SHCI_C2_BLE_INIT_OPTIONS_LL_HOST      (0<<0)
#define SHCI_C2_BLE_INIT_OPTIONS_EXT_ADV      (1<<3)
/**
 * Options extension
 */
#define SHCI_C2_BLE_INIT_OPTIONS_APPEARANCE_WRITABLE (1<<0)
#define SHCI_C2_BLE_INIT_OPTIONS_APPEARANCE_READONLY (0<<0)
#define SHCI_C2_BLE_INIT_RX_MODEL_AGC_RSSI_LEGACY    (0<<0)
#define SHCI_C2_BLE_INIT_RX_MODEL_AGC_RSSI_BLOCKER   (1<<0)
#define SHCI_C2_BLE_INIT_BLE_CORE_5_2                11
#define SHCI_C2_BLE_INIT_BLE_CORE_5_4                13
#define SHCI_C2_BLE_INIT_CFG_BLE_LS_NOCALIB          (0<<0)
#define SHCI_C2_BLE_INIT_CFG_BLE_LS_CALIB            (1<<0)

enum { EXT_PA_ENABLED_LOW, EXT_PA_ENABLED_HIGH };
enum { EXT_PA_DISABLED, EXT_PA_ENABLED };

#define SHCI_C2_CONFIG_CONFIG1_BIT0_BLE_NVM_DATA_TO_SRAM (1<<0)
#define SHCI_C2_CONFIG_EVTMASK1_BIT0_ERROR_NOTIF_ENABLE  (1<<0)

/**
 * @param Ip: BLE
 * @param FlagRadioLowPowerOn: True or false
 */
uint8_t SHCI_C2_RADIO_AllowLowPower(uint8_t Ip, uint8_t FlagRadioLowPowerOn);
"#;
    let domains = with_fixture(source, |unit| shci::header_domains(unit, source)).unwrap();
    let fmt = |cmd: &str, member: &str| {
        domains[&(cmd.to_owned(), member.to_owned())]
            .items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "Options"),
        [
            "0x01: SHCI_C2_BLE_INIT_OPTIONS_LL_ONLY",
            "0x08: SHCI_C2_BLE_INIT_OPTIONS_EXT_ADV",
        ]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "Options_extension"),
        ["0x01: SHCI_C2_BLE_INIT_OPTIONS_APPEARANCE_WRITABLE"]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "LsSource"),
        ["0x01: SHCI_C2_BLE_INIT_CFG_BLE_LS_CALIB"]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "rx_model_config"),
        [
            "0x00: SHCI_C2_BLE_INIT_RX_MODEL_AGC_RSSI_LEGACY",
            "0x01: SHCI_C2_BLE_INIT_RX_MODEL_AGC_RSSI_BLOCKER",
        ]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "ble_core_version"),
        [
            "11: SHCI_C2_BLE_INIT_BLE_CORE_5_2",
            "13: SHCI_C2_BLE_INIT_BLE_CORE_5_4",
        ]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "CentralSca"),
        ["0: 251 ppm to 500 ppm", "7: 0 ppm to 20 ppm"]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "ExtendedPacketLengthEnable"),
        ["0: Disable", "1: Enable"]
    );
    assert_eq!(
        fmt("SHCI_C2_BLE_Init", "ViterbiEnable"),
        ["0: Enable", "1: Disable"]
    );
    assert_eq!(
        fmt("SHCI_C2_ExtpaConfig", "gpio_polarity"),
        ["0x00: EXT_PA_ENABLED_LOW", "0x01: EXT_PA_ENABLED_HIGH"]
    );
    assert_eq!(
        fmt("SHCI_C2_ExtpaConfig", "gpio_status"),
        ["0x00: EXT_PA_DISABLED", "0x01: EXT_PA_ENABLED"]
    );
    assert_eq!(
        fmt("SHCI_C2_Config", "Config1"),
        ["0x01: SHCI_C2_CONFIG_CONFIG1_BIT0_BLE_NVM_DATA_TO_SRAM"]
    );
    assert_eq!(
        fmt("SHCI_C2_Config", "EvtMask1"),
        ["0x01: SHCI_C2_CONFIG_EVTMASK1_BIT0_ERROR_NOTIF_ENABLE"]
    );
    assert_eq!(
        fmt("SHCI_C2_RADIO_AllowLowPower", "FlagRadioLowPowerOn"),
        ["0: false", "1: true"]
    );
}

/// The generated headers document a parameter addressing an ATT bearer with
/// both of its ranges.
const BEARER_DOC: &str = r#"
/**
 * @brief ACI_SET_NAME
 * @param Mode Mode.
 * @param Name_Length Length of Name.
 * @param Name Name.
 * @param Interval Specifies the ATT bearer for which the command
 *        applies.
 *        Values:
 *        - 0x0000 ... 0x0EFF: Unenhanced ATT bearer (the parameter is the
 *          connection handle)
 *        - 0xEA00 ... 0xEA3F: Enhanced ATT bearer (the LSB-byte of the
 *          parameter is the connection-oriented channel index)
 * @return Value indicating success or error code.
 */
tBleStatus aci_set_name(uint8_t Mode, uint8_t Name_Length, const uint8_t *Name, uint16_t Interval);
"#;

#[test]
fn bearers_come_from_the_header_documentation() {
    let commands = command_fixture(&format!("{BEARER_DOC}{SET_NAME}")).unwrap();
    let bearers = commands[0]
        .bearers
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(bearers, ["Interval: 0xEA00..=0xEA3F"]);

    let commands = command_fixture(SET_NAME).unwrap();
    assert!(commands[0].bearers.is_empty());
}

#[test]
fn bearer_ranges_are_read_not_guessed() {
    let bearers = c::bearers_in(
        "/** @param Connection_Handle Values:\n *  - 0x0000 ... 0x0EFF: connection\n \
         *  - 0xEA00 ... 0xEA1F: Enhanced ATT bearer\n * @param Offset 0xEA00 is not in it\n \
         * @return Status */",
    );
    assert!(
        bearers
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("Offset documents a value at 0xEA that is not a range"),
        "{bearers:?}"
    );

    let bearers = c::bearers_in(
        "/** @param Connection_Handle Values:\n *  - 0xEA00 ... 0xEA1F: Enhanced ATT bearer\n \
         * @return 0xEA00 is not a parameter */",
    )
    .unwrap();
    assert_eq!(bearers[0].to_string(), "Connection_Handle: 0xEA00..=0xEA1F");

    let error = c::bearers_in("/** @param Handle 0xEA00 ... 0xEA1F or 0xEA40 ... 0xEA7F */")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("several enhanced ATT bearer ranges"),
        "{error}"
    );
}

#[test]
fn maximum_sizes_are_read_across_lines() {
    let members = c::maximum_sized_in(
        "/** @param Num_Subevents Number of subevents\n \
         * @param Subevent_Param All fields are repeated 'Num_Subevents' times. Note: the\n \
         *        indicated size is the maximum size.\n * @return Value indicating success */",
    );
    assert_eq!(members, ["Subevent_Param"]);
}

#[test]
fn incomplete_structures_are_not_trusted() {
    let layout = |members: &[&str]| {
        Layout::Fields(
            members
                .iter()
                .map(|member| member.parse().unwrap())
                .collect(),
        )
    };
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|&name| name.to_owned())
            .collect::<Vec<_>>()
    };
    let params = layout(&["Connection_Handle: u16"]);
    let returns = layout(&["Status: u8", "Connection_Handle: u16", "RSSI: u8"]);
    // The echoed handle is not returned again.
    let checked = crate::wba::returned_in_order(
        "hci_read_rssi",
        &params,
        returns.clone(),
        &names(&["Connection_Handle", "RSSI"]),
    );
    assert_eq!(checked, returns);
    let checked = crate::wba::returned_in_order(
        "hci_read_rssi",
        &params,
        returns,
        &names(&["Connection_Handle", "RSSI", "Missing"]),
    );
    assert!(matches!(checked, Layout::Unresolved(_)), "{checked:?}");

    let bounded = crate::wba::bounded_by_maximum(
        "hci_le_set_periodic_advertising_subevent_data",
        layout(&["Num_Subevents: u8", "Subevent_Param: [u8; 252]"]),
        &names(&["Subevent_Param"]),
    )
    .unwrap();
    assert!(matches!(bounded, Layout::Unresolved(_)), "{bounded:?}");
    assert!(
        crate::wba::bounded_by_maximum(
            "x",
            layout(&["Num_Subevents: u8"]),
            &names(&["Num_Subevents"])
        )
        .is_err()
    );
}

#[test]
fn domains_come_from_the_header_documentation() {
    let commands = command_fixture(&format!("{BEARER_DOC}{SET_NAME}")).unwrap();
    let (member, returned, domain) = &commands[0].domains[0];
    assert_eq!((member.as_str(), *returned), ("Interval", false));
    let items = domain
        .items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        [
            "0x0000..=0x0EFF: Unenhanced ATT bearer (the parameter is the connection handle)",
            "0xEA00..=0xEA3F: Enhanced ATT bearer (the LSB-byte of the parameter is the \
             connection-oriented channel index)",
        ]
    );
}

/// Written as the generated headers write them, from `aci_gap_set_discoverable`,
/// `aci_gap_init`, STM32WBA's `aci_hal_pta_set_priority`, and
/// `hci_read_transmit_power_level`.
const DOMAIN_DOC: &str = "/**
 * @brief Documented values.
 *
 * @param Advertising_Interval_Min Minimum advertising interval.
 *        Time = N * 0.625 ms.
 *        Values:
 *        - 0x0020 (20.000 ms)  ... 0x4000 (10240.000 ms)
 * @param Conn_Interval_Min Connection interval minimum value suggested by
 *        Peripheral.
 *        Values:
 *        - 0x0000 (NaN)
 *        - 0xFFFF (NaN) : No specific minimum
 *        - 0x0006 (7.50 ms)  ... 0x0C80 (4000.00 ms)
 * @param Role Bitmap of allowed roles.
 *        Flags:
 *        - 0x01: Peripheral
 *        - 0x02: Broadcaster
 * @param Priority_Mask Determines which priorities are in effect.
 *        Flags:
 *        - 0x00000001: Mode 0 to 7: PTA_FORCED_PRIORITY_HIGH_VALUE
 *        - 0x00000004: Mode 0: PTA_GENERIC_PRIORITY_CONN_ADV;
 *                      Mode 2 or 3: PTA_LINK_PRIORITY_CONFIG_LINK_LOSS_LIMIT
 * @param device_name_char_len Length of the device name characteristic
 * @param[out] Transmit_Power_Level Size: 1 Octet (signed integer)
 *        Units: dBm
 *        Values:
 *        - -30 ... 20
 * @return Value indicating success or error code.
 */";

#[test]
fn domains_read_values_flags_units_and_notes() {
    let domains = crate::domains::domains_in(DOMAIN_DOC).unwrap();
    let summary = domains
        .iter()
        .map(|(member, returned, domain)| {
            let items = domain
                .items
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{member}{} {:?} [{items}] {:?}",
                if *returned { " (out)" } else { "" },
                domain.kind,
                domain.unit_us
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [
            "Advertising_Interval_Min Values [0x0020..=0x4000] Some(625)",
            "Conn_Interval_Min Values [0x0000: NaN, 0x0006..=0x0C80, 0xFFFF: No specific \
             minimum] Some(1250)",
            "Role Flags [0x01: Peripheral, 0x02: Broadcaster] None",
            "Priority_Mask Flags [0x00000001: Mode 0 to 7: PTA_FORCED_PRIORITY_HIGH_VALUE, \
             0x00000004: Mode 0: PTA_GENERIC_PRIORITY_CONN_ADV; Mode 2 or 3: \
             PTA_LINK_PRIORITY_CONFIG_LINK_LOSS_LIMIT] None",
            "Transmit_Power_Level (out) Values [-30..=20] None",
        ]
    );
}

#[test]
fn flags_that_are_not_single_bits_are_dropped() {
    // STM32WBA's CS events list two 4-bit reasons in one byte as `Flags:`.
    let flags = |items: &[&str]| Domain {
        kind: DomainKind::Flags,
        items: items.iter().map(|item| item.parse().unwrap()).collect(),
        unit_us: None,
    };
    let layout = Layout::Fields(Vec::new());
    let mut report = snapshot::Report::new("1.10.0".parse().unwrap());
    let kept = snapshot::resolved_domains(
        &mut report,
        "hci_le_cs_subevent_result_event",
        vec![
            (
                "Role".into(),
                false,
                flags(&["0x00: None", "0x02: Broadcaster"]),
            ),
            (
                "Abort_Reason".into(),
                false,
                flags(&["0x00: None", "0x03: Channel map"]),
            ),
        ],
        |_| Some(&layout),
    );
    assert_eq!(
        kept.iter().map(|(member, _, _)| member).collect::<Vec<_>>(),
        ["Role"]
    );
    assert_eq!(
        report.dropped_flags,
        [(
            "hci_le_cs_subevent_result_event".to_owned(),
            "Abort_Reason".to_owned()
        )]
    );
}

#[test]
fn domains_exceeding_member_width_are_dropped() {
    // STM32CubeWB 1.25.0 documents `Char_Desc_Value_Max_Len` as `0..=512`
    // although the wire parameter is a `u8`.
    let values = |items: &[&str]| Domain {
        kind: DomainKind::Values,
        items: items.iter().map(|item| item.parse().unwrap()).collect(),
        unit_us: None,
    };
    let layout = Layout::Fields(vec![
        stm32wb_catalog::Field::new(
            "Enc_Key_Size",
            stm32wb_catalog::FieldType::Scalar(stm32wb_catalog::Scalar::U8),
        ),
        stm32wb_catalog::Field::new(
            "Char_Desc_Value_Max_Len",
            stm32wb_catalog::FieldType::Scalar(stm32wb_catalog::Scalar::U8),
        ),
    ]);
    let mut report = snapshot::Report::new("1.25.0".parse().unwrap());
    let kept = snapshot::resolved_domains(
        &mut report,
        "aci_gatt_add_char_desc",
        vec![
            ("Enc_Key_Size".into(), false, values(&["0x07..=0x10"])),
            (
                "Char_Desc_Value_Max_Len".into(),
                false,
                values(&["0..=512"]),
            ),
        ],
        |_| Some(&layout),
    );
    assert_eq!(
        kept.iter().map(|(member, _, _)| member).collect::<Vec<_>>(),
        ["Enc_Key_Size"]
    );
    assert_eq!(
        report.dropped_out_of_range,
        [(
            "aci_gatt_add_char_desc".to_owned(),
            "Char_Desc_Value_Max_Len".to_owned()
        )]
    );

    // On STM32WBA, `aci_gatt_add_char_desc` has an unresolved union layout, so
    // the width check falls back to its declared `_cpN` scalar member.
    let unresolved = Layout::Unresolved("Char_Desc_Uuid_t is a union without a selector".into());
    let mut records = BTreeMap::new();
    records.insert(
        "aci_gatt_add_char_desc_cp0".into(),
        c::CRecord {
            packed: true,
            union: false,
            size: 16,
            fields: vec![c::CField {
                name: "Char_Desc_Uuid".into(),
                ty: c::CType::Record("Char_Desc_Uuid_t".into()),
                comment: None,
            }],
        },
    );
    records.insert(
        "aci_gatt_add_char_desc_cp1".into(),
        c::CRecord {
            packed: true,
            union: false,
            size: 1,
            fields: vec![c::CField {
                name: "Char_Desc_Value_Max_Len".into(),
                ty: c::CType::Scalar(stm32wb_catalog::Scalar::U8),
                comment: None,
            }],
        },
    );
    records.insert(
        "aci_gatt_add_char_desc_cp2".into(),
        c::CRecord {
            packed: true,
            union: false,
            size: 1,
            fields: vec![c::CField {
                name: "Enc_Key_Size".into(),
                ty: c::CType::Scalar(stm32wb_catalog::Scalar::U8),
                comment: None,
            }],
        },
    );
    let mut report = snapshot::Report::new("1.11.0".parse().unwrap());
    let kept = snapshot::resolved_domains_with(
        &mut report,
        "aci_gatt_add_char_desc",
        vec![
            ("Enc_Key_Size".into(), false, values(&["7..=16"])),
            (
                "Char_Desc_Value_Max_Len".into(),
                false,
                values(&["0..=512"]),
            ),
        ],
        |_| Some(&unresolved),
        |member, returned| {
            crate::declared::member_scalar(
                "aci_gatt_add_char_desc",
                &records,
                false,
                returned,
                member,
            )
        },
    );
    assert_eq!(
        kept.iter().map(|(member, _, _)| member).collect::<Vec<_>>(),
        ["Enc_Key_Size"]
    );
    assert_eq!(
        report.deferred_domains,
        [(
            "aci_gatt_add_char_desc".to_owned(),
            "Enc_Key_Size".to_owned()
        )]
    );
    assert_eq!(
        report.dropped_out_of_range,
        [(
            "aci_gatt_add_char_desc".to_owned(),
            "Char_Desc_Value_Max_Len".to_owned()
        )]
    );
}

#[test]
fn domains_are_read_not_guessed() {
    let error = |comment: &str| format!("{:#}", crate::domains::domains_in(comment).unwrap_err());
    let unit = error(
        "/**\n * @param Interval Values:\n *        Values:\n *        \
         - 0x0020 (20.000 ms)  ... 0x4000 (10000.000 ms)\n */",
    );
    assert!(unit.contains("is written as 20.000 ms"), "{unit}");
    let stray = error(
        "/**\n * @param Mode Values\n *        Values:\n *        - 0x00: Off\n *     \
         Note: in the middle of the list\n */",
    );
    assert!(stray.contains("not an item"), "{stray}");
    let twice = error(
        "/**\n * @param Mode Mode\n *        Values:\n *        - 0x00: Off\n *        \
         Flags:\n *        - 0x01: On\n */",
    );
    assert!(twice.contains("two lists"), "{twice}");
    let value = error("/**\n * @param Mode Mode\n *        Values:\n *        - zero: Off\n */");
    assert!(value.contains("is not a value"), "{value}");
}

#[test]
fn structure_fields_list_their_values() {
    let comment = "/**\n   * Duration of advertising set.\n   * Time = N * 10 ms.\n   * Values:\n   \
                   * - 0x0000 (0 ms) : No advertising duration.\n   \
                   * - 0x0001 (10 ms)  ... 0xFFFF (655350 ms) : Advertising\n   \
                   *   duration\n   */";
    let domain = crate::domains::field_domain("Adv_Set_t.Duration", comment)
        .unwrap()
        .unwrap();
    let items = domain
        .items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        [
            "0x0000: No advertising duration.",
            "0x0001..=0xFFFF: Advertising duration"
        ]
    );
    assert_eq!(domain.unit_us, Some(10_000));
    assert_eq!(
        crate::domains::field_domain("T.Handle", "/**\n   * A handle.\n   */").unwrap(),
        None
    );

    let error = |comment: &str| {
        format!(
            "{:#}",
            crate::domains::field_domain("T.Mode", comment).unwrap_err()
        )
    };
    let indent = error("/**\n   *   Values:\n   * - 0x00: Off\n   */");
    assert!(indent.contains("indented 3 rather than 1"), "{indent}");
    let stray = error("/**\n   * Values:\n   * - 0x00: Off\n   *  Note: stray\n   */");
    assert!(stray.contains("not an item"), "{stray}");
}

#[test]
fn lists_outside_their_place_are_errors() {
    let error = |comment: &str| format!("{:#}", crate::domains::domains_in(comment).unwrap_err());
    let indent = error("/**\n * @param Mode Mode\n *      Values:\n *        - 0x00: Off\n */");
    assert!(indent.contains("indented 6 rather than 8"), "{indent}");
    let outside = error("/**\n * Values:\n * - 0x00: Off\n */");
    assert!(outside.contains("outside any @param block"), "{outside}");
}

#[test]
fn audit_rejects_a_missing_annotations_file() {
    let catalog = stm32wb_catalog::Catalog::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../stm32wb-catalog/catalog/stm32wb.toml"),
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let error = crate::audit(&catalog, &directory.path().join("missing.toml")).unwrap_err();
    assert!(error.to_string().contains("could not read"), "{error}");
}

/// A parameter part after a gap in the `_cpN` numbering is not dropped.
#[test]
fn declared_parts_have_no_gaps() {
    let layout = |parts: &str| {
        with_fixture(parts, |unit| {
            declared::command("aci_x", Completion::CommandStatus, &c::records(unit)).0
        })
    };
    let contiguous = layout(
        "typedef __PACKED_STRUCT { uint8_t A; } aci_x_cp0;
         typedef __PACKED_STRUCT { uint8_t B; } aci_x_cp1;",
    );
    assert_eq!(contiguous.fields().map(<[_]>::len), Some(2));
    let gap = layout(
        "typedef __PACKED_STRUCT { uint8_t A; } aci_x_cp0;
         typedef __PACKED_STRUCT { uint8_t C; } aci_x_cp2;",
    );
    let Layout::Unresolved(reason) = gap else {
        panic!("{gap:?}");
    };
    assert!(reason.contains("aci_x_cp2 follows a gap"), "{reason}");
}

#[test]
fn direct_signatures_read_exact_symbols_and_c_types() {
    let source = r#"
typedef __PACKED_UNION { uint16_t Uuid_16; uint8_t Uuid_128[16]; } Service_UUID_t;
typedef __PACKED_STRUCT { uint8_t Address_Type; uint8_t Address[6]; } Bonded_Device_Entry_t;
typedef struct { uint16_t Interval; uint16_t Window; } Aligned_Param_t;
tBleStatus ACI_GATT_ADD_SERVICE(
    uint8_t Service_UUID_Type,
    const Service_UUID_t* Service_UUID,
    uint8_t Service_Type,
    uint8_t Max_Attribute_Records,
    uint16_t* Service_Handle
);
tBleStatus aci_gap_get_bonded_devices(
    uint8_t* Num_of_Addresses,
    Bonded_Device_Entry_t* Bonded_Device_Entry
);
void bad_return(uint8_t A);
tBleStatus bad_param(void* Raw);
tBleStatus bad_aligned_record(const Aligned_Param_t* Param);
"#;
    let signatures = with_fixture(source, |unit| {
        c::main_file_entities(unit)
            .into_iter()
            .filter(|entity| entity.get_kind() == clang::EntityKind::FunctionDecl)
            .filter(|entity| {
                !matches!(
                    entity.get_name().as_deref(),
                    Some("hci_send_req" | "Osal_MemCpy" | "Osal_MemSet")
                )
            })
            .map(|entity| {
                let name = entity.get_name().unwrap();
                (name, c::direct_signature(entity, "fixture"))
            })
            .collect::<BTreeMap<_, _>>()
    });

    let add = signatures["ACI_GATT_ADD_SERVICE"].as_ref().unwrap();
    assert_eq!(add.symbol, "ACI_GATT_ADD_SERVICE");
    let rendered = add
        .params
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        rendered,
        [
            "Service_UUID_Type: u8",
            "Service_UUID: *const Service_UUID_t",
            "Service_Type: u8",
            "Max_Attribute_Records: u8",
            "Service_Handle: *mut u16",
        ]
    );

    let bonded = signatures["aci_gap_get_bonded_devices"].as_ref().unwrap();
    assert_eq!(bonded.symbol, "aci_gap_get_bonded_devices");
    let rendered = bonded
        .params
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        rendered,
        [
            "Num_of_Addresses: *mut u8",
            "Bonded_Device_Entry: *mut Bonded_Device_Entry_t",
        ]
    );

    assert!(
        signatures["bad_return"]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("return type")
    );
    assert!(
        signatures["bad_param"]
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("unsupported direct C type")
    );
    let aligned_err = signatures["bad_aligned_record"].as_ref().unwrap_err();
    assert!(
        format!("{aligned_err:#}").contains("alignment"),
        "expected alignment error, got: {aligned_err:#}"
    );
}

#[test]
fn documented_completions_update_status_only_wrappers() {
    let status_only = SET_NAME.replace("rq.event = 0x0F;\n", "");
    let mut commands = command_fixture(&status_only).unwrap();
    assert_eq!(commands[0].completion, Completion::CommandComplete);
    assert!(commands[0].returns.is_some());

    let documented = BTreeMap::from([(
        crate::docs::Key::Command(CommandScope::Vendor, 0xFC83),
        crate::docs::Documented {
            name: "ACI_SET_NAME".to_owned(),
            profiles: Vec::new(),
        },
    )]);
    let completions =
        BTreeMap::from([("ACI_SET_NAME".to_owned(), Some(Completion::CommandStatus))]);
    snapshot::apply_documented_completions(&mut commands, &documented, &completions).unwrap();
    assert_eq!(commands[0].completion, Completion::CommandStatus);
    assert_eq!(commands[0].returns, None);

    // A Command Status entry whose wrapper reads a `resp` struct is an error.
    commands[0].status_only_return = false;
    let error = snapshot::apply_documented_completions(&mut commands, &documented, &completions)
        .unwrap_err()
        .to_string();
    assert!(error.contains("returns a payload"), "{error}");
}
