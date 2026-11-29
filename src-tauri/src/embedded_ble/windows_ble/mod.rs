//! Windows-only BLE implementation for Listener embedded audio.
//!
//! Extracted from the former nested `mod windows_ble` in `embedded_ble.rs`
//! for AI maintainability. Parent module owns shared types and public wrappers.

use super::DeviceSettingsCommandTransport;
use denzic_ble_windows::{
    advertisement_manufacturer_data_summary, advertisement_swift_pair_display_name,
    bluetooth_name_matches_any, bluetooth_name_matches_expected, buffer_to_vec, configret_detail,
    device_information_bluetooth_address, device_information_display_name,
    device_information_property_bool, device_information_property_string, hidden_command,
    push_unique_address, run_hidden_pwsh_script, scan_ble_advertisements_by_name,
    start_gatt_write_with_option_async, wait_gatt_write_result, write_cccd_with_timeout,
    write_gatt_value_status_with_timeout, write_gatt_value_with_timeout,
    WINDOWS_AEP_BLE_IS_CONNECTABLE_PROPERTY, WINDOWS_AEP_DEVICE_ADDRESS_PROPERTY,
    WINDOWS_AEP_IS_CONNECTED_PROPERTY, WINDOWS_AEP_IS_PAIRED_PROPERTY,
    WINDOWS_AEP_IS_PRESENT_PROPERTY, WINDOWS_BLE_AEP_CONNECTABLE_SELECTOR,
    WINDOWS_BLE_AEP_SELECTOR,
};
pub(super) use denzic_ble_windows::{
    decode_bthport_device_name, normalize_pnp_device_instance_id,
    parse_bluetooth_address_from_device_id, parse_bluetooth_address_hex,
};
use std::cell::RefCell;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::{mpsc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serialport::{SerialPortInfo, SerialPortType};
use windows::core::{IInspectable, GUID, HSTRING, PCWSTR};
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattCharacteristicProperties,
    GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus,
    GattDeviceService, GattSession, GattSessionStatus, GattSessionStatusChangedEventArgs, GattWriteResult,
    GattValueChangedEventArgs, GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothAddressType, BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
    BluetoothLEPreferredConnectionParameters, BluetoothLEPreferredConnectionParametersRequest,
};
use windows::Devices::Enumeration::{
    DeviceAccessStatus, DeviceClass, DeviceInformation, DeviceInformationCustomPairing,
    DeviceInformationKind, DeviceInformationPairing, DevicePairingKinds,
    DevicePairingRequestedEventArgs, DevicePairingResultStatus, DeviceUnpairingResultStatus,
};
use windows::Foundation::{EventRegistrationToken, IAsyncOperation, TypedEventHandler};
use windows::Storage::Streams::DataWriter;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Locate_DevNodeW, CM_Query_And_Remove_SubTreeW, CM_LOCATE_DEVNODE_NORMAL,
    CM_LOCATE_DEVNODE_PHANTOM, CM_REMOVE_NO_RESTART, CM_REMOVE_UI_NOT_OK, CR_NO_SUCH_DEVINST,
    CR_NO_SUCH_DEVNODE, CR_SUCCESS, PNP_VETO_TYPE,
};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
use winreg::RegKey;

const SERVICE_UUID: GUID = GUID::from_u128(0x710af845_6d9f_6583_0c4d_9e5b3bc3091a);
const NOTIFY_UUID: GUID = GUID::from_u128(0x710af845_6d9f_6583_0c4d_9e5b3bc3091b);
const AUDIO_CONTROL_UUID: GUID = GUID::from_u128(0x710af845_6d9f_6583_0c4d_9e5b3bc3091e);
const OTA_SERVICE_UUID: GUID = GUID::from_u128(denzic_ota_core::GATT_SERVICE_UUID_U128);
const LISTENER_OTA_V1_SERVICE_UUID: GUID = OTA_SERVICE_UUID;
const LISTENER_OTA_V1_CONTROL_UUID: GUID = GUID::from_u128(denzic_ota_core::GATT_CONTROL_UUID_U128);
const LISTENER_OTA_V1_DATA_UUID: GUID = GUID::from_u128(denzic_ota_core::GATT_DATA_UUID_U128);
/// Second OTA data lane (platform dual-lane contract / DATA_B).
const LISTENER_OTA_V1_DATA_B_UUID: GUID = GUID::from_u128(denzic_ota_core::GATT_DATA_B_UUID_U128);
const LISTENER_OTA_V1_STATUS_UUID: GUID = GUID::from_u128(denzic_ota_core::GATT_STATUS_UUID_U128);
const OTA_READINESS_UUID: GUID = GUID::from_u128(0x710af845_6d9f_6583_0c4d_9e5b3bc3091c);
const OTA_CAPABILITIES_UUID: GUID = GUID::from_u128(0x710af845_6d9f_6583_0c4d_9e5b3bc3091d);
const DEVICE_SETTINGS_REVISION_UUID: GUID =
    GUID::from_u128(denzic_device_control_v1_core::SETTINGS_REVISION_CHARACTERISTIC_UUID_U128);

const DIAGNOSTIC_SERVICE_UUID: GUID =
    GUID::from_u128(denzic_observability_v1_core::DIAG_LOG_GATT_SERVICE_UUID_U128);
const DIAGNOSTIC_CONTROL_UUID: GUID =
    GUID::from_u128(denzic_observability_v1_core::DIAG_LOG_GATT_CONTROL_UUID_U128);
const DIAGNOSTIC_DATA_UUID: GUID =
    GUID::from_u128(denzic_observability_v1_core::DIAG_LOG_GATT_DATA_UUID_U128);
const DIAGNOSTIC_COUNT_UUID: GUID =
    GUID::from_u128(denzic_observability_v1_core::DIAG_LOG_GATT_COUNT_UUID_U128);
const DIS_SERVICE_UUID: GUID = GUID::from_u128(0x0000180a_0000_1000_8000_00805f9b34fb);
const DIS_MODEL_NUMBER_UUID: GUID = GUID::from_u128(0x00002a24_0000_1000_8000_00805f9b34fb);
const DIS_FIRMWARE_REVISION_UUID: GUID = GUID::from_u128(0x00002a26_0000_1000_8000_00805f9b34fb);
const DIS_HARDWARE_REVISION_UUID: GUID = GUID::from_u128(0x00002a27_0000_1000_8000_00805f9b34fb);
const DIS_SOFTWARE_REVISION_UUID: GUID = GUID::from_u128(0x00002a28_0000_1000_8000_00805f9b34fb);
const BATTERY_SERVICE_UUID: GUID = GUID::from_u128(0x0000180f_0000_1000_8000_00805f9b34fb);
const BATTERY_LEVEL_UUID: GUID = GUID::from_u128(0x00002a19_0000_1000_8000_00805f9b34fb);

fn release_winrt_bluetooth_object<T>(object: T) {
    // Windows.Devices.Bluetooth.dll has repeatedly access-violated when Close
    // races an in-flight discovery, GATT operation, or queued event callback.
    // Event sources are detached and GATT maintenance is released separately;
    // dropping the COM reference lets WinRT finish its asynchronous teardown.
    drop(object);
}

const RECONNECT_COOLDOWN: Duration = Duration::from_millis(350);
const RECEIVE_POLL_INTERVAL: Duration = Duration::from_millis(100);
const TYPE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(8);
// Renew both transport and visible Type readiness (the latter can expire in
// 12 s). Periodic writes are polled asynchronously so ENSURE/STOP can proceed.
const TYPE_HEARTBEAT_WRITE_TIMEOUT: Duration = Duration::from_millis(750);
const POST_OTA_TYPE_READY_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const TYPE_READY_RECOVERY_PAIRING_ADV_PROBE_TIMEOUT: Duration = Duration::from_millis(900);
const CAPTURE_NOTIFICATION_INFO_LOG_LIMIT: usize = 4;
const GATT_READY_TIMEOUT: Duration = Duration::from_secs(8);
const GATT_READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
const CCCD_ENABLE_TIMEOUT: Duration = Duration::from_secs(8);
const CCCD_ENABLE_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(750),
    Duration::from_millis(1500),
];
const NOTIFY_TARGET_OPEN_RETRY_DELAYS: [Duration; 7] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1000),
    Duration::from_millis(2000),
    Duration::from_millis(3000),
    Duration::from_millis(5000),
    Duration::from_millis(8000),
];
const NOTIFY_TARGET_OPEN_OTA_POST_CONFIRM_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(250), Duration::from_millis(500)];
const POST_OTA_NOTIFY_LINK_READY_TIMEOUT: Duration = Duration::from_millis(1500);
const POST_OTA_NOTIFY_LINK_STABLE_FOR: Duration = Duration::from_millis(250);
const AUDIO_CONTROL_DISCOVERY_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(150),
    Duration::from_millis(350),
    Duration::from_millis(750),
    Duration::from_millis(1500),
];
const ACTIVE_CAPTURE_LINK_RECOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const EC11_HARDWARE_RECOVERY_ACK_WRITE_TIMEOUT: Duration = Duration::from_millis(16);
const EC11_HARDWARE_RECOVERY_PREPARE_TIMEOUT: Duration = Duration::from_millis(1500);
const EC11_HARDWARE_RECOVERY_DISCONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const DIAGNOSTIC_PULL_CANDIDATE_DELAY: Duration = Duration::from_millis(350);
pub(super) const LISTENER_OTA_V1_PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);
const OTA_WRITE_TIMEOUT: Duration = LISTENER_OTA_V1_PROGRESS_TIMEOUT;
const OTA_SYNC_WRITE_TIMEOUT: Duration = Duration::from_secs(25);
const OTA_ABORT_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const OTA_FINISH_WRITE_TIMEOUT: Duration = Duration::from_secs(45);
const TYPE_READY_COMMAND_ENV: &str = "LISTENER_TYPE_EMBEDDED_BLE_READY_COMMAND";
const AUDIO_ADVERTISEMENT_SCAN_TIMEOUT: Duration = Duration::from_secs(12);
const BLE_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
const BLE_PAIRING_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(45);
const BLE_PAIRING_FAST_AEP_FALLBACK_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(6);
const BLE_PAIRING_PROMPT_TIMEOUT: Duration = Duration::from_secs(45);
const BLE_PAIRING_FAST_FAILURE_AEP_FALLBACK_THRESHOLD: Duration = Duration::from_secs(5);
const BLE_PAIRING_PROMPT_SUPPRESS_WINDOW: Duration = Duration::from_secs(60 * 60);
const BLE_PAIRING_MAINTENANCE_MAX_WINDOW: Duration = Duration::from_secs(3 * 60);
const BLE_PAIRING_MAINTENANCE_MUTEX_NAME: PCWSTR =
    windows::core::w!("Local\\Denzic.Listener.Type.PairingMaintenance");
const BLE_OTA_OPERATION_MUTEX_NAME: PCWSTR =
    windows::core::w!("Local\\Denzic.Listener.Type.BleOtaOperation");
const BLE_OTA_PREPARATION_MUTEX_NAME: PCWSTR =
    windows::core::w!("Local\\Denzic.Listener.Type.BleOtaPreparation");
const BACKGROUND_LISTENER_DEFERRED_FOR_OTA: &str =
    "embedded_ble_background_listener_deferred_for_ota";
const BLE_RECENT_PAIRING_FAST_GATT_WINDOW: Duration = Duration::from_secs(45);
const BLE_ADAPTER_RESTART_SETTLE: Duration = Duration::from_millis(2500);
const BLE_PAIRING_IN_PROGRESS_SETTLE: Duration = Duration::from_millis(2200);
const DEVICE_SETTINGS_SERIAL_BAUD_RATE: u32 = 115_200;
const DEVICE_SETTINGS_SERIAL_READ_CHUNK_BYTES: usize = 256;
const RECOVERY_CONTROL_SERIAL_DRAIN_MAX_DURATION: Duration = Duration::from_millis(350);
const RECOVERY_CONTROL_SERIAL_DRAIN_QUIET_DURATION: Duration = Duration::from_millis(60);
const RECOVERY_CONTROL_SERIAL_ACK_MAX_DURATION: Duration = Duration::from_secs(2);
const RECOVERY_CONTROL_SERIAL_ACK_MIN_DURATION: Duration = Duration::from_millis(800);

// A background capture owns the cross-process GATT gate.  Keep its caller's
// cancellation flag available to the blocking WinRT wait helpers so a rename,
// OTA handoff, or recovery cleanup does not leave an obsolete target holding
// the gate until its long Windows timeout expires.
thread_local! {
    static ACTIVE_NOTIFY_CAPTURE_CANCEL: RefCell<Option<Arc<AtomicBool>>> = RefCell::new(None);
}

static NOTIFY_CAPTURE_SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);

struct NotifyCaptureCancelScope {
    previous: Option<Arc<AtomicBool>>,
}

impl NotifyCaptureCancelScope {
    fn install(cancel_requested: &Arc<AtomicBool>) -> Self {
        let previous = ACTIVE_NOTIFY_CAPTURE_CANCEL.with(|slot| {
            std::mem::replace(&mut *slot.borrow_mut(), Some(Arc::clone(cancel_requested)))
        });
        Self { previous }
    }
}

impl Drop for NotifyCaptureCancelScope {
    fn drop(&mut self) {
        ACTIVE_NOTIFY_CAPTURE_CANCEL.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

fn notify_capture_cancel_requested() -> bool {
    ACTIVE_NOTIFY_CAPTURE_CANCEL.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|cancel| cancel.load(Ordering::SeqCst))
    })
}

fn notify_capture_cancelled_error(label: &str) -> String {
    format!("BLE {label} cancelled by background listener recovery")
}

fn ble_wait_cancel() -> denzic_ble_windows::BleCancel {
    ACTIVE_NOTIFY_CAPTURE_CANCEL.with(|slot| match slot.borrow().as_ref() {
        Some(token) => {
            denzic_ble_windows::BleCancel::new(Arc::clone(token), "background listener recovery")
        }
        None => denzic_ble_windows::BleCancel::NONE,
    })
}

pub(super) fn notify_capture_session_active() -> bool {
    NOTIFY_CAPTURE_SESSION_ACTIVE.load(Ordering::SeqCst)
}
const DEVICE_SETTINGS_SERIAL_DRAIN_MAX_DURATION: Duration = Duration::from_millis(1800);
const DEVICE_SETTINGS_SERIAL_DRAIN_QUIET_DURATION: Duration = Duration::from_millis(180);
const DEFAULT_BLUETOOTH_TARGET_NAME: &str = "listener";
const BTHPORT_DEVICE_CACHE_REGISTRY_PATH: &str =
    r"SYSTEM\CurrentControlSet\Services\BTHPORT\Parameters\Devices";
const ATT_WRITE_HEADER_BYTES: usize = 3;
const ATT_DEFAULT_PAYLOAD_BYTES: usize = 20;
const SERVICE_UUID_TEXT: &str = "710af845-6d9f-6583-0c4d-9e5b3bc3091a";
const OTA_SERVICE_UUID_TEXT: &str = denzic_ota_core::GATT_SERVICE_UUID;
// OTA and diagnostic transports are shared across Denzic products. Their
// presence grants no Listener identity, pairing or cache-cleanup authority.
// Only the Listener audio service can discover an otherwise unknown address.
const LISTENER_SERVICE_UUID_TEXTS: [&str; 1] = [SERVICE_UUID_TEXT];
// Catch-up status after each SYNC: short interval so flash lag resolves without
// counting a full-window recovery.
const LISTENER_OTA_V1_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(8);
const LISTENER_OTA_V1_PROTOCOL_MAX_CHUNK_PAYLOAD_BYTES: usize = 500;
// Preserve the measured daily profile until an independently RF-qualified
// aligned-profile trial demonstrates a gain. The old965-us envelope fits only
// 226 encrypted plaintext octets; a configured251-octet limit alone is not
// proof that the controller can emit a full encrypted251-octet packet.
const LISTENER_OTA_V1_CHUNK_PAYLOAD_BYTES: usize = 443;
const LISTENER_OTA_V1_LL_PAYLOAD_BYTES: usize = 251;
const LISTENER_OTA_V1_L2CAP_ATT_OFFSET_BYTES: usize = 4 + ATT_WRITE_HEADER_BYTES + 4;
const LISTENER_OTA_V1_PACKET_PROFILE_ENV: &str = "LISTENER_OTA_PACKET_PROFILE";

// ATT capacity describes the link, not the daily packing policy. Applying
// the daily443 ceiling here made aligned251 select240 even at MTU517.
fn listener_ota_v1_link_payload_capacity(att_payload_bytes: usize) -> usize {
    att_payload_bytes
        .saturating_sub(denzic_ota_core::DATA_HEADER_BYTES)
        .min(LISTENER_OTA_V1_PROTOCOL_MAX_CHUNK_PAYLOAD_BYTES)
        .max(1)
}

// One bounded, explicit trial profile; old packages and the daily default stay
// compatible. This changes packing within v1's existing offset/max500 contract,
// not its wire headers, image identity, reordering or checksum semantics.
fn listener_ota_v1_packet_payload(
    manifest_max: usize,
    gatt_max: usize,
    profile: Option<&str>,
) -> Result<usize, String> {
    let limit = manifest_max.min(gatt_max).min(LISTENER_OTA_V1_PROTOCOL_MAX_CHUNK_PAYLOAD_BYTES);
    if limit == 0 { return Err("OTA payload capacity is zero".to_string()); }
    match profile {
        None | Some("") | Some("daily") => Ok(limit.min(LISTENER_OTA_V1_CHUNK_PAYLOAD_BYTES)),
        Some("aligned251") => {
            let packets = (limit + LISTENER_OTA_V1_L2CAP_ATT_OFFSET_BYTES)
                / LISTENER_OTA_V1_LL_PAYLOAD_BYTES;
            if packets == 0 {
                return Err("aligned251 requires capacity for one complete251-octet LL payload".to_string());
            }
            Ok(packets * LISTENER_OTA_V1_LL_PAYLOAD_BYTES - LISTENER_OTA_V1_L2CAP_ATT_OFFSET_BYTES)
        }
        Some(value) => Err(format!("Unsupported {LISTENER_OTA_V1_PACKET_PROFILE_ENV}={value}; use daily or aligned251")),
    }
}

fn listener_ota_v1_sync_progress_confirms_prime(
    sync_pending: bool, state: u8, error: u8, written: u32, expected: u32,
) -> bool {
    sync_pending && state == denzic_ota_core::STATE_RECEIVING
        && matches!(error, denzic_ota_core::ERROR_NONE | denzic_ota_core::ERROR_OFFSET_MISMATCH)
        && expected > 0 && written > 0 && written <= expected
}
// Dual-lane DATA+DATA_B + device reorder. The first response-bearing status
// hands Windows' 15 ms firmware-update request back to the firmware-owned
// 7.5 ms link. A 64-chunk first window bounds that warm-up while still exceeding
// the instantaneous 40-write host pipeline; later windows return to 400.
// The firmware places NimBLE allocations in PSRAM and reserves 128 controller
// ACL receive buffers. A 40-write link-aligned burst needs at most 80
// fragments, leaving 48 buffers for control and notification traffic.
const LISTENER_OTA_V1_DEFAULT_WINDOW_CHUNKS: usize = 400;
// Keep the retained WinRT request only long enough to prove real on-air bulk
// progress, then let firmware restore the 7.5 ms link for full-size windows.
const LISTENER_OTA_V1_FIRST_WINDOW_CHUNKS: usize = 64;
const LISTENER_OTA_V1_WWR_PIPELINE_DEPTH: usize = 40;
// WinRT marks WriteWithoutResponse operations complete when queued to the
// controller, not when every packet has crossed the air. Four 7.5 ms events
// let the fixed 40-write tail drain before the response-bearing SYNC.
const LISTENER_OTA_V1_WWR_AIR_DRAIN_HOLD: Duration = Duration::from_millis(30);
// Cold link only: first windows stay small until active_link_confirmed.
const LISTENER_OTA_V1_INACTIVE_LINK_WINDOW_CHUNKS: usize = 64;
const LISTENER_OTA_V1_WINDOW_ENV: &str = "LISTENER_OTA_V1_WINDOW_CHUNKS";
const LISTENER_OTA_V1_STATUS_READ_TIMEOUT: Duration = Duration::from_secs(3);
const LISTENER_OTA_WINRT_DLE_PRIME_MIN_HOLD: Duration = Duration::from_millis(500);
const LISTENER_OTA_PRE_BEGIN_LINK_TIMEOUT: Duration = Duration::from_secs(3);

const LISTENER_OTA_V1_HANDOFF_DISCOVERY_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
];
const RECORDING_STOP_ACTIVE_CONTROL_TIMEOUT: Duration = Duration::from_millis(700);
const DIS_SERVICE_UUID_TEXT: &str = "0000180a-0000-1000-8000-00805f9b34fb";
const BLE_TARGET_ADDRESS_CACHE_WINDOW: Duration = Duration::from_secs(60 * 60);
const BLE_RENAME_ADDRESS_GRACE_WINDOW: Duration = Duration::from_secs(10 * 60);
const BLE_RECOVERY_ADDRESS_TYPE_WINDOW: Duration = Duration::from_secs(60);
const BLE_DEVICE_STATE_FILE: &str = "ble_device_state.json";
const STARTUP_NOTIFY_FAST_PATH_TIMEOUT: Duration = Duration::from_millis(2500);
const STARTUP_NOTIFY_FAST_PATH_OPERATION_TIMEOUT: Duration = Duration::from_millis(1200);
const STARTUP_NOTIFY_FAST_PATH_GATT_TIMEOUT: Duration = Duration::from_millis(1800);
const STARTUP_NATIVE_HID_PERSISTED_GATT_TIMEOUT: Duration = Duration::from_millis(600);
const POST_OTA_UNCACHED_GATT_TIMEOUT: Duration = Duration::from_millis(2000);
const POST_OTA_UNCACHED_CACHE_MODES: [BluetoothCacheMode; 1] = [BluetoothCacheMode::Uncached];
const POST_OTA_VERIFIED_CACHED_GATT_TIMEOUT: Duration = Duration::from_millis(1000);
const POST_OTA_VERIFIED_CACHED_CACHE_MODES: [BluetoothCacheMode; 1] = [BluetoothCacheMode::Cached];
const OTA_REBOOT_GENERATION_BOUNDARY_TIMEOUT: Duration = Duration::from_millis(4000);
static OTA_REBOOT_NEW_GENERATION_CONNECTED: AtomicBool = AtomicBool::new(false);
static OTA_REBOOT_NEW_GENERATION_ATT_READY: AtomicBool = AtomicBool::new(false);
static RUNTIME_BLUETOOTH_TARGET_NAME: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static RUNTIME_BLUETOOTH_TARGET_ADDRESS: OnceLock<Mutex<Option<RuntimeBluetoothTargetAddress>>> =
    OnceLock::new();
// A rename handoff belongs to the settings operation. Ordinary discovery may
// refresh the runtime route, but cannot replace or create this authority.
static OWNED_BLUETOOTH_RENAME_HANDOFF: OnceLock<Mutex<Option<RuntimeBluetoothTargetAddress>>> =
    OnceLock::new();
static RECENT_RECOVERY_ADDRESS_TYPE: OnceLock<Mutex<Option<RecoveryAddressTypeState>>> =
    OnceLock::new();
static NATIVE_WINDOWS_HID_PAIRING_VISIBLE: AtomicBool = AtomicBool::new(false);
static OTA_POST_CONFIRM_NOTIFY_TARGET_ADDRESS: OnceLock<Mutex<Option<u64>>> = OnceLock::new();
static OTA_POST_CONFIRM_DEVICE_HOLD: OnceLock<Mutex<Option<BluetoothLEDevice>>> = OnceLock::new();
static OTA_POST_CONFIRM_SESSION_HOLD: OnceLock<Mutex<Option<GattSession>>> = OnceLock::new();
static NATIVE_WINDOWS_HID_PAIRING_ADDRESSES: OnceLock<Mutex<Vec<u64>>> = OnceLock::new();
static NATIVE_WINDOWS_HID_PRESENT_PREFETCH_RUNNING: AtomicBool = AtomicBool::new(false);
static NATIVE_WINDOWS_HID_PRESENT_PREFETCH_RESULT: OnceLock<
    Mutex<Option<Result<Vec<u64>, String>>>,
> = OnceLock::new();
static LAST_PAIRING_PROMPT: OnceLock<Mutex<Option<PairingPromptThrottleState>>> = OnceLock::new();
static LISTENER_PAIRING_MAINTENANCE_TOKEN: AtomicUsize = AtomicUsize::new(1);

fn hold_listener_ota_post_confirm_device(device: &BluetoothLEDevice) {
    let Ok(mut slot) = OTA_POST_CONFIRM_DEVICE_HOLD
        .get_or_init(|| Mutex::new(None))
        .lock()
    else {
        log::warn!("[embedded-ble] OTA post-confirm device hold slot is poisoned");
        return;
    };
    *slot = Some(device.clone());
    log::info!(
        "[embedded-ble] retained post-OTA confirmation device handle until TYPE:READY takeover"
    );
}

fn hold_listener_ota_post_confirm_session(session: &GattSession) {
    let Ok(mut slot) = OTA_POST_CONFIRM_SESSION_HOLD
        .get_or_init(|| Mutex::new(None))
        .lock()
    else {
        log::warn!("[embedded-ble] OTA post-confirm GATT session hold slot is poisoned");
        return;
    };
    if let Some(previous) = slot.replace(session.clone()) {
        release_gatt_maintain_request(&previous, "replaced stale post-OTA confirmation hold");
    }
    log::info!("[embedded-ble] retained post-OTA GATT session until TYPE:READY takeover");
}

fn release_listener_ota_post_confirm_device() {
    let Ok(mut slot) = OTA_POST_CONFIRM_DEVICE_HOLD
        .get_or_init(|| Mutex::new(None))
        .lock()
    else {
        return;
    };
    if slot.take().is_some() {
        log::info!(
            "[embedded-ble] released post-OTA confirmation device handle after TYPE:READY takeover"
        );
    }
    drop(slot);
    if let Ok(mut session_slot) = OTA_POST_CONFIRM_SESSION_HOLD
        .get_or_init(|| Mutex::new(None))
        .lock()
    {
        if let Some(session) = session_slot.take() {
            release_gatt_maintain_request(&session, "post-OTA TYPE:READY ownership takeover");
            log::info!("[embedded-ble] released post-OTA GATT session after TYPE:READY takeover");
        }
    }
}

enum BleCaptureSignal {
    Notification(Vec<u8>),
    Disconnected(String),
    GattSessionInactive(String),
    GattSessionActive,
}

struct AudioControlRequest {
    bytes: Vec<u8>,
    label: String,
    timeout: Duration,
    queued_at: Instant,
    cancelled: Arc<AtomicBool>,
    result_tx: mpsc::Sender<Result<(), String>>,
}

const PROCESSING_HINT_SUPERSEDED: &str = "BLE processing hint superseded by capture control";

impl AudioControlRequest {
    fn is_processing_hint(&self) -> bool {
        matches!(
            self.bytes.as_slice(),
            b"VREC:PROCESSING:START\n" | b"VREC:PROCESSING:STOP\n"
                | b"VREC:PROCESSING:DONE\n" | b"VREC:PROCESSING:WARN\n"
        )
    }

    fn skip_processing_hint(self) {
        let _ = self.result_tx.send(Err(PROCESSING_HINT_SUPERSEDED.to_owned()));
    }
}

#[derive(Clone)]
struct ActiveAudioControlSender {
    capture_id: u64,
    tx: mpsc::Sender<AudioControlRequest>,
    readiness: Arc<CaptureControlReadiness>,
    bluetooth_address: Option<u64>,
    settings_service: Option<GattDeviceService>,
    settings_control: Option<GattCharacteristic>,
    settings_device: Option<BluetoothLEDevice>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum CaptureControlState {
    Opening,
    Ready,
    Unavailable,
    Quarantined,
    Closed,
}

struct CaptureControlReadiness(std::sync::atomic::AtomicU8);

impl CaptureControlReadiness {
    fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(CaptureControlState::Opening as u8))
    }

    fn is_ready(&self) -> bool {
        self.0.load(Ordering::Acquire) == CaptureControlState::Ready as u8
    }

    fn transition(&self, next: CaptureControlState) {
        let mut previous = self.0.load(Ordering::Acquire);
        loop {
            if previous == CaptureControlState::Closed as u8
                || (previous == CaptureControlState::Quarantined as u8
                    && next != CaptureControlState::Closed)
                || previous == next as u8
            {
                return;
            }
            match self.0.compare_exchange_weak(
                previous, next as u8, Ordering::AcqRel, Ordering::Acquire,
            ) {
                Ok(_) => {
                    audio_control_readiness_notification().send_replace(());
                    return;
                }
                Err(current) => previous = current,
            }
        }
    }
}

fn audio_control_readiness_notification() -> &'static tokio::sync::watch::Sender<()> {
    static CHANGED: OnceLock<tokio::sync::watch::Sender<()>> = OnceLock::new();
    CHANGED.get_or_init(|| tokio::sync::watch::channel(()).0)
}

pub(super) async fn wait_for_listener_ota_control_ready(timeout: Duration) -> Result<(), String> {
    let mut changed = audio_control_readiness_notification().subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        changed.borrow_and_update();
        if active_audio_control_sender().is_some_and(|active| active.readiness.is_ready()) {
            return Ok(());
        }
        tokio::time::timeout_at(deadline, changed.changed())
            .await
            .map_err(|_| format!(
                "Listener OTA control capture did not become writable within {} ms",
                timeout.as_millis()
            ))?
            .map_err(|_| "Listener OTA control readiness observer closed".to_string())?;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AcceptedWakeCaptureOwner {
    request_id: u32,
    capture_id: u64,
    generation: u64,
}

static ACCEPTED_WAKE_OWNER_GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct RuntimeBluetoothTargetAddress {
    address: u64,
    target_name: String,
    learned_at: Instant,
    valid_for: Duration,
}

#[derive(Clone)]
struct RecoveryAddressTypeState {
    address: u64,
    address_type: BluetoothAddressType,
    observed_at: Instant,
}

fn remember_recovery_pairing_address_type(
    address: u64,
    address_type: BluetoothAddressType,
    context: &str,
) {
    if address == 0 || address_type == BluetoothAddressType::Unspecified {
        return;
    }
    if let Ok(mut slot) = RECENT_RECOVERY_ADDRESS_TYPE
        .get_or_init(|| Mutex::new(None))
        .lock()
    {
        *slot = Some(RecoveryAddressTypeState {
            address,
            address_type,
            observed_at: Instant::now(),
        });
        log::info!(
            "[embedded-ble] remembered typed recovery identity address={address:012X} address_type={address_type:?} context={context}"
        );
    }
}

fn recent_recovery_pairing_address_type(address: u64) -> Option<BluetoothAddressType> {
    let mut slot = RECENT_RECOVERY_ADDRESS_TYPE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()?;
    let state = slot.as_ref()?.clone();
    if state.address != address || state.observed_at.elapsed() >= BLE_RECOVERY_ADDRESS_TYPE_WINDOW {
        if state.observed_at.elapsed() >= BLE_RECOVERY_ADDRESS_TYPE_WINDOW {
            *slot = None;
        }
        return None;
    }
    Some(state.address_type)
}

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
struct PersistedBleDeviceState {
    #[serde(default)]
    last_successful_address: Option<String>,
    #[serde(default)]
    target_name: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    last_ghost_prune_at: Option<String>,
    #[serde(default)]
    last_ghost_prune_keep_address: Option<String>,
}

fn active_audio_control_slot() -> &'static Mutex<Option<ActiveAudioControlSender>> {
    static SLOT: OnceLock<Mutex<Option<ActiveAudioControlSender>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn active_audio_control_sender() -> Option<ActiveAudioControlSender> {
    active_audio_control_slot().lock().ok()?.clone()
}

fn ota_control_dispatch_allowed(capture_id: u64) -> bool {
    active_audio_control_sender().is_some_and(|active| {
        active.capture_id == capture_id && active.readiness.is_ready()
    })
}

fn accepted_wake_capture_owner_slot() -> &'static Mutex<Option<AcceptedWakeCaptureOwner>> {
    static SLOT: OnceLock<Mutex<Option<AcceptedWakeCaptureOwner>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn remember_accepted_wake_capture_owner(request_id: u32, capture_id: u64) {
    if let Ok(mut slot) = accepted_wake_capture_owner_slot().lock() {
        // Revoke older queued/in-flight retries before admitting the new owner.
        // The generation also fences an old failure that registers its retry
        // after this cancellation pass has completed.
        cancel_wake_abort_retries_for_new_owner();
        let generation = ACCEPTED_WAKE_OWNER_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        *slot = Some(AcceptedWakeCaptureOwner {
            request_id,
            capture_id,
            generation,
        });
    }
}

fn take_accepted_wake_capture_owner(request_id: u32) -> Option<AcceptedWakeCaptureOwner> {
    let mut slot = accepted_wake_capture_owner_slot().lock().ok()?;
    if slot
        .as_ref()
        .is_some_and(|owner| owner.request_id == request_id)
    {
        slot.take()
    } else {
        None
    }
}

fn clear_accepted_wake_capture_owner(capture_id: u64) {
    let Ok(mut slot) = accepted_wake_capture_owner_slot().lock() else {
        return;
    };
    if slot
        .as_ref()
        .is_some_and(|owner| owner.capture_id == capture_id)
    {
        *slot = None;
    }
}

fn clear_active_audio_control_sender(capture_id: u64) {
    let Ok(mut slot) = active_audio_control_slot().lock() else {
        return;
    };
    if slot
        .as_ref()
        .is_some_and(|active| active.capture_id == capture_id)
    {
        if let Some(active) = slot.as_ref() {
            active.readiness.transition(CaptureControlState::Closed);
        }
        *slot = None;
        clear_accepted_wake_capture_owner(capture_id);
        log::info!("[embedded-ble] capture #{capture_id}: audio control sender cleared");
    }
}

struct ActiveAudioControlRegistration {
    capture_id: u64,
    readiness: Arc<CaptureControlReadiness>,
}

impl ActiveAudioControlRegistration {
    fn install(capture_id: u64, tx: mpsc::Sender<AudioControlRequest>, target: &OpenNotifyTarget) -> Self {
        let readiness = Arc::new(CaptureControlReadiness::new());
        Self::install_sender(ActiveAudioControlSender { capture_id, tx, readiness, bluetooth_address: target.bluetooth_address, settings_service: target.service.clone(), settings_control: target.control.clone(), settings_device: target.device.clone() })
    }

    // Register the control lease independently from the WinRT notification
    // characteristic. Queue/lifecycle regressions can exercise this same path
    // without opening a device or manufacturing an invalid WinRT interface.
    fn install_sender(sender: ActiveAudioControlSender) -> Self {
        let capture_id = sender.capture_id;
        let readiness = Arc::clone(&sender.readiness);
        if let Ok(mut slot) = active_audio_control_slot().lock() {
            *slot = Some(sender);
            audio_control_readiness_notification().send_replace(());
            log::info!("[embedded-ble] capture #{capture_id}: audio control sender registered");
        }
        Self { capture_id, readiness }
    }
}

impl Drop for ActiveAudioControlRegistration {
    fn drop(&mut self) {
        self.readiness.transition(CaptureControlState::Closed);
        clear_accepted_wake_capture_owner(self.capture_id);
        clear_active_audio_control_sender(self.capture_id);
    }
}

#[derive(Default)]
struct BleFreshGattGateState {
    last_closed_at: Option<Instant>,
}

fn fresh_gatt_gate() -> &'static Mutex<BleFreshGattGateState> {
    static GATE: OnceLock<Mutex<BleFreshGattGateState>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(BleFreshGattGateState::default()))
}

struct BleFreshGattGuard {
    guard: MutexGuard<'static, BleFreshGattGateState>,
    label: &'static str,
    started_at: Instant,
}

impl BleFreshGattGuard {
    fn enter(label: &'static str) -> Result<Self, String> {
        let guard = fresh_gatt_gate()
            .lock()
            .map_err(|_| "BLE fresh GATT gate is poisoned".to_string())?;
        if let Some(last_closed_at) = guard.last_closed_at {
            let elapsed = last_closed_at.elapsed();
            if elapsed < RECONNECT_COOLDOWN {
                let delay = RECONNECT_COOLDOWN - elapsed;
                log::info!(
                    "[embedded-ble] {label}: waiting {} ms before fresh GATT operation",
                    delay.as_millis()
                );
                std::thread::sleep(delay);
            }
        }
        log::info!("[embedded-ble] {label}: entered fresh GATT operation gate");
        Ok(Self {
            guard,
            label,
            started_at: Instant::now(),
        })
    }
}

impl Drop for BleFreshGattGuard {
    fn drop(&mut self) {
        self.guard.last_closed_at = Some(Instant::now());
        log::info!(
            "[embedded-ble] {}: released fresh GATT operation gate after {} ms",
            self.label,
            self.started_at.elapsed().as_millis()
        );
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureTerminalBehavior {
    StopCapture,
    ContinueListening,
}

fn notify_cccd_prereset_required(terminal_behavior: CaptureTerminalBehavior) -> bool {
    terminal_behavior == CaptureTerminalBehavior::StopCapture
}

pub fn capture_notifications_once(timeout: Duration) -> Result<Vec<Vec<u8>>, String> {
    let mut notifications = Vec::new();
    capture_notification_events(timeout, &mut |event| {
        notifications.push(event.notification);
        Ok(())
    })?;
    Ok(notifications)
}

pub(super) fn diagnostic_snapshot() -> crate::embedded_ble::BleDiagnosticSnapshot {
    let mut errors = Vec::new();
    let audio_services = match diagnostic_service_entries(
        "audio",
        SERVICE_UUID_TEXT,
        SERVICE_UUID,
        "audio service discovery",
    ) {
        Ok(entries) => entries,
        Err(err) => {
            errors.push(err);
            Vec::new()
        }
    };
    let ota_services = match diagnostic_service_entries(
        "ota",
        OTA_SERVICE_UUID_TEXT,
        OTA_SERVICE_UUID,
        "OTA service discovery",
    ) {
        Ok(entries) => entries,
        Err(err) => {
            errors.push(err);
            Vec::new()
        }
    };
    let diagnostic_services = match diagnostic_service_entries(
        "diagnostic",
        crate::embedded_ble::DIAGNOSTIC_SERVICE_UUID_TEXT,
        DIAGNOSTIC_SERVICE_UUID,
        "diagnostic log service discovery",
    ) {
        Ok(entries) => entries,
        Err(err) => {
            errors.push(err);
            Vec::new()
        }
    };
    let firmware_snapshot = firmware_ota_device_snapshot();
    if let Some(detail) = firmware_snapshot.detail.as_ref() {
        errors.push(detail.clone());
    }

    crate::embedded_ble::BleDiagnosticSnapshot {
        captured_at: crate::embedded_ble::utc_now_rfc3339(),
        platform: "windows",
        audio_service_uuid: SERVICE_UUID_TEXT,
        ota_service_uuid: OTA_SERVICE_UUID_TEXT,
        diagnostic_service_uuid: crate::embedded_ble::DIAGNOSTIC_SERVICE_UUID_TEXT,
        dis_service_uuid: DIS_SERVICE_UUID_TEXT,
        configured_device_address: configured_bluetooth_address()
            .map(crate::embedded_ble::format_bluetooth_address),
        audio_services,
        ota_services,
        diagnostic_services,
        firmware_snapshot,
        errors,
    }
}

fn diagnostic_service_entries(
    selector_name: &'static str,
    service_uuid_text: &'static str,
    service_uuid: GUID,
    label: &str,
) -> Result<Vec<crate::embedded_ble::BleDiagnosticServiceEntry>, String> {
    let selector = GattDeviceService::GetDeviceSelectorFromUuid(service_uuid)
        .map_err(|err| format!("BLE diagnostic {label} selector failed: {err}"))?;
    let devices = DeviceInformation::FindAllAsyncAqsFilter(&selector)
        .map_err(|err| format!("BLE diagnostic {label} query failed: {err}"))
        .and_then(|op| wait_async_operation(op, BLE_DISCOVERY_TIMEOUT, label))?;
    let count = devices
        .Size()
        .map_err(|err| format!("BLE diagnostic {label} collection size failed: {err}"))?;
    let mut entries = Vec::new();
    for index in 0..count {
        let info = devices
            .GetAt(index)
            .map_err(|err| format!("BLE diagnostic {label} entry {index} read failed: {err}"))?;
        let name = info
            .Name()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        let id = info
            .Id()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        entries.push(crate::embedded_ble::BleDiagnosticServiceEntry {
            selector: selector_name,
            service_uuid: service_uuid_text,
            index,
            name,
            bluetooth_address: parse_bluetooth_address_from_device_id(&id)
                .map(crate::embedded_ble::format_bluetooth_address),
            id,
        });
    }
    Ok(entries)
}

include!("unpair.rs");

#[derive(Clone)]
struct ListenerUnpairCandidate {
    label: String,
    info: DeviceInformation,
}

#[derive(Clone)]
struct ListenerPairingCandidate {
    label: String,
    info: DeviceInformation,
    address: Option<u64>,
    fresh_pairing_advertisement: bool,
}

#[derive(Clone)]
struct PairingPromptThrottleState {
    target_name: String,
    attempted_at: Instant,
}

#[derive(Clone)]
struct PairingMaintenanceState {
    owner: &'static str,
    target_name: String,
    started_at: Instant,
    token: usize,
}

struct PairingMaintenanceProcessGuard {
    handle: HANDLE,
    owner: &'static str,
    target_name: String,
}

impl Drop for PairingMaintenanceProcessGuard {
    fn drop(&mut self) {
        if let Err(err) = unsafe { ReleaseMutex(self.handle) } {
            log::warn!(
                "[embedded-ble] release Listener pairing maintenance mutex failed owner={} target={:?}: {err}",
                self.owner,
                self.target_name
            );
        }
        if let Err(err) = unsafe { CloseHandle(self.handle) } {
            log::warn!(
                "[embedded-ble] close Listener pairing maintenance mutex failed owner={} target={:?}: {err}",
                self.owner,
                self.target_name
            );
        }
    }
}

struct BleOtaProcessGuard {
    handle: HANDLE,
    owner: &'static str,
}

impl Drop for BleOtaProcessGuard {
    fn drop(&mut self) {
        if let Err(err) = unsafe { ReleaseMutex(self.handle) } {
            log::warn!(
                "[embedded-ble] release BLE OTA operation mutex failed owner={}: {err}",
                self.owner
            );
        }
        if let Err(err) = unsafe { CloseHandle(self.handle) } {
            log::warn!(
                "[embedded-ble] close BLE OTA operation mutex failed owner={}: {err}",
                self.owner
            );
        }
    }
}

struct BleOtaPreparationGuard {
    handle: HANDLE,
    owner: &'static str,
}

impl Drop for BleOtaPreparationGuard {
    fn drop(&mut self) {
        if let Err(err) = unsafe { ReleaseMutex(self.handle) } {
            log::warn!(
                "[embedded-ble] release BLE OTA preparation mutex failed owner={}: {err}",
                self.owner
            );
        }
        if let Err(err) = unsafe { CloseHandle(self.handle) } {
            log::warn!(
                "[embedded-ble] close BLE OTA preparation mutex failed owner={}: {err}",
                self.owner
            );
        }
    }
}

struct PairingMaintenanceGuard {
    owner: &'static str,
    target_name: String,
    token: usize,
    _process_guard: PairingMaintenanceProcessGuard,
}

impl Drop for PairingMaintenanceGuard {
    fn drop(&mut self) {
        let lock = listener_pairing_maintenance_slot();
        let Ok(mut guard) = lock.lock() else {
            return;
        };
        let Some(state) = guard.as_ref() else {
            return;
        };
        if state.token == self.token {
            log::info!(
                "[embedded-ble] Listener pairing maintenance finished owner={} target={:?}",
                self.owner,
                self.target_name
            );
            *guard = None;
        }
    }
}

#[derive(Clone)]
struct ListenerPnpRemoveCandidate {
    label: String,
    instance_id: String,
    name: String,
    address: Option<u64>,
    is_ble_device_root: bool,
}

#[derive(Clone)]
pub(super) struct ListenerPnpEntry {
    pub(super) name: String,
    pub(super) instance_id: String,
    pub(super) address: Option<u64>,
    pub(super) has_listener_service_signature: bool,
    pub(super) is_ble_device_root: bool,
    pub(super) is_listener_hid_keyboard: bool,
}

#[derive(Clone)]
struct ListenerBthPortCacheCandidate {
    label: String,
    address_key: String,
    name: String,
    address: Option<u64>,
}

enum DeviceUnpairOutcome {
    Unpaired,
    AlreadyUnpaired,
}

enum DevicePairingOutcome {
    Paired,
    AlreadyPaired,
}

#[derive(Clone)]
struct RecentPairingFastGattState {
    target_name: String,
    address: Option<u64>,
    attempted_at: Instant,
}

fn recent_pairing_fast_gatt_slot() -> &'static Mutex<Option<RecentPairingFastGattState>> {
    static SLOT: OnceLock<Mutex<Option<RecentPairingFastGattState>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn listener_pairing_maintenance_slot() -> &'static Mutex<Option<PairingMaintenanceState>> {
    static SLOT: OnceLock<Mutex<Option<PairingMaintenanceState>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn listener_pairing_maintenance_active_for_state(
    state: &PairingMaintenanceState,
    now: Instant,
) -> bool {
    now.saturating_duration_since(state.started_at) < BLE_PAIRING_MAINTENANCE_MAX_WINDOW
}

fn try_acquire_listener_pairing_process_mutex(
    owner: &'static str,
    target_name: &str,
) -> Option<PairingMaintenanceProcessGuard> {
    let handle =
        unsafe { CreateMutexW(None, false, BLE_PAIRING_MAINTENANCE_MUTEX_NAME) }.map_err(
            |err| {
                log::warn!(
                    "[embedded-ble] create Listener pairing maintenance mutex failed owner={owner} target={target_name:?}: {err}"
                );
                err
            },
        ).ok()?;
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
        return Some(PairingMaintenanceProcessGuard {
            handle,
            owner,
            target_name: target_name.to_string(),
        });
    }
    if wait != WAIT_TIMEOUT {
        log::warn!(
            "[embedded-ble] Listener pairing maintenance mutex wait returned {wait:?} owner={owner} target={target_name:?}"
        );
    }
    if let Err(err) = unsafe { CloseHandle(handle) } {
        log::warn!(
            "[embedded-ble] close deferred Listener pairing maintenance mutex failed owner={owner} target={target_name:?}: {err}"
        );
    }
    None
}

fn try_acquire_ble_ota_process_mutex(owner: &'static str) -> Option<BleOtaProcessGuard> {
    let handle = unsafe { CreateMutexW(None, false, BLE_OTA_OPERATION_MUTEX_NAME) }
        .map_err(|err| {
            log::warn!("[embedded-ble] create BLE OTA operation mutex failed owner={owner}: {err}");
            err
        })
        .ok()?;
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
        return Some(BleOtaProcessGuard { handle, owner });
    }
    if wait != WAIT_TIMEOUT {
        log::warn!("[embedded-ble] BLE OTA operation mutex wait returned {wait:?} owner={owner}");
    }
    if let Err(err) = unsafe { CloseHandle(handle) } {
        log::warn!(
            "[embedded-ble] close deferred BLE OTA operation mutex failed owner={owner}: {err}"
        );
    }
    None
}

fn acquire_ble_ota_process_mutex(owner: &'static str) -> Result<BleOtaProcessGuard, String> {
    try_acquire_ble_ota_process_mutex(owner).ok_or_else(|| {
        format!("BLE OTA is already active in another Listener Type process ({owner}).")
    })
}

fn try_acquire_ble_ota_preparation_mutex(owner: &'static str) -> Option<BleOtaPreparationGuard> {
    let handle = unsafe { CreateMutexW(None, false, BLE_OTA_PREPARATION_MUTEX_NAME) }
        .map_err(|err| {
            log::warn!(
                "[embedded-ble] create BLE OTA preparation mutex failed owner={owner}: {err}"
            );
            err
        })
        .ok()?;
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
        return Some(BleOtaPreparationGuard { handle, owner });
    }
    if wait != WAIT_TIMEOUT {
        log::warn!("[embedded-ble] BLE OTA preparation mutex wait returned {wait:?} owner={owner}");
    }
    if let Err(err) = unsafe { CloseHandle(handle) } {
        log::warn!(
            "[embedded-ble] close deferred BLE OTA preparation mutex failed owner={owner}: {err}"
        );
    }
    None
}

fn acquire_ble_ota_preparation_mutex(
    owner: &'static str,
) -> Result<BleOtaPreparationGuard, String> {
    try_acquire_ble_ota_preparation_mutex(owner).ok_or_else(|| {
        format!("BLE OTA preparation is already active in another Listener Type process ({owner}).")
    })
}

fn ble_ota_process_mutex_busy() -> bool {
    match try_acquire_ble_ota_process_mutex("probe") {
        Some(_guard) => false,
        None => true,
    }
}

pub(super) fn is_background_listener_deferred_for_ota_error(err: &str) -> bool {
    err.contains(BACKGROUND_LISTENER_DEFERRED_FOR_OTA)
}

fn background_listener_deferred_for_ota_error() -> String {
    BACKGROUND_LISTENER_DEFERRED_FOR_OTA.to_string()
}

include!("pairing.rs");

include!("pnp_cache.rs");

pub fn pull_firmware_diagnostic_log(
    timeout: Duration,
) -> crate::embedded_ble::FirmwareDiagnosticLogPull {
    match pull_firmware_diagnostic_log_inner(timeout) {
        Ok(pull) => pull,
        Err(err) => {
            log::warn!("[embedded-ble] firmware diagnostic log pull unavailable: {err}");
            crate::embedded_ble::FirmwareDiagnosticLogPull::offline("windows", err)
        }
    }
}

fn pull_firmware_diagnostic_log_inner(
    timeout: Duration,
) -> Result<crate::embedded_ble::FirmwareDiagnosticLogPull, String> {
    let timeout = timeout.clamp(Duration::from_secs(3), Duration::from_secs(60));
    let candidates = diagnostic_target_candidates()?;
    let mut errors = Vec::new();

    for candidate in candidates {
        let label = candidate.label().to_string();
        match candidate
            .open()
            .and_then(|target| pull_firmware_diagnostic_log_from_target(timeout, target))
        {
            Ok(pull) => {
                log::info!("[embedded-ble] firmware diagnostic log pull succeeded via {label}");
                return Ok(pull);
            }
            Err(err) => {
                log::warn!(
                    "[embedded-ble] firmware diagnostic log candidate {label} failed: {err}"
                );
                errors.push(format!("{label}: {err}"));
            }
        }

        std::thread::sleep(DIAGNOSTIC_PULL_CANDIDATE_DELAY);
    }

    Err(format!(
        "No usable Listener BLE diagnostic target completed export: {}",
        if errors.is_empty() {
            "no candidates attempted".to_string()
        } else {
            errors.join("; ")
        }
    ))
}

fn pull_firmware_diagnostic_log_from_target(
    timeout: Duration,
    target: OpenDiagnosticTarget,
) -> Result<crate::embedded_ble::FirmwareDiagnosticLogPull, String> {
    let control = target.control.clone();
    let data = target.data.clone();
    let count = target.count.clone();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let handler = TypedEventHandler::<GattCharacteristic, GattValueChangedEventArgs>::new(
        move |_sender, args| {
            if let Some(args) = args {
                if let Ok(buffer) = args.CharacteristicValue() {
                    if let Ok(bytes) = buffer_to_vec(&buffer) {
                        let _ = tx.send(bytes);
                    }
                }
            }
            Ok(())
        },
    );
    let mut cleanup = DiagnosticNotifyCleanup::new(target);
    let token = data
        .ValueChanged(&handler)
        .map_err(|err| format!("BLE diagnostic ValueChanged registration failed: {err}"))?;
    cleanup.set_token(token);
    let status =
        write_cccd_notify_with_retry(0, "diagnostic log", &data, CCCD_ENABLE_TIMEOUT, None)?;
    if status != GattCommunicationStatus::Success {
        return Err(format!(
            "BLE diagnostic notify CCCD write returned status={status:?}"
        ));
    }

    let initial_count = read_diagnostic_count(&count)?;
    let mut export_started = false;
    let result = (|| -> Result<crate::embedded_ble::FirmwareDiagnosticLogPull, String> {
        write_diagnostic_control(&control, "{\"op\":\"start\"}", timeout, "start")?;
        export_started = true;
        let export_count_snapshot = read_diagnostic_count(&count)?;
        let mut offset = 0usize;
        let mut raw_event_bytes = Vec::new();
        let mut chunks = Vec::new();

        while offset < export_count_snapshot as usize {
            let command = format!("{{\"op\":\"read\",\"offset\":{offset}}}");
            write_diagnostic_control(&control, &command, timeout, "read")?;
            let packet = receive_diagnostic_chunk_packet(&rx, offset, timeout)?;
            let (event_count, header_offset, firmware_crc, payload) =
                parse_diagnostic_chunk(&packet, offset)?;
            if header_offset != offset as u32 {
                return Err(format!(
                    "BLE diagnostic chunk offset mismatch: host={offset} firmware_header={header_offset}"
                ));
            }
            let host_crc = denzic_ota_core::crc32_ieee(payload);
            if host_crc != firmware_crc {
                return Err(format!(
                    "BLE diagnostic chunk CRC mismatch: offset={offset} firmware={} host={}",
                    crate::embedded_ble::format_crc32(firmware_crc),
                    crate::embedded_ble::format_crc32(host_crc)
                ));
            }
            chunks.push(crate::embedded_ble::FirmwareDiagnosticLogChunk {
                offset,
                event_count,
                value_bytes: packet.len(),
                events_crc32: crate::embedded_ble::format_crc32(firmware_crc),
            });
            raw_event_bytes.extend_from_slice(payload);
            offset += usize::from(event_count);
            if offset < export_count_snapshot as usize {
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        write_diagnostic_control(&control, "{\"op\":\"stop\"}", timeout, "stop")?;
        export_started = false;
        let final_count = read_diagnostic_count(&count)?;
        Ok(crate::embedded_ble::FirmwareDiagnosticLogPull::from_events(
            "windows",
            initial_count,
            export_count_snapshot,
            final_count,
            chunks,
            raw_event_bytes,
        ))
    })();

    if export_started {
        let _ = write_diagnostic_control(&control, "{\"op\":\"stop\"}", timeout, "stop");
    }
    cleanup.disable_notify();
    result
}

include!("recording_control.rs");

fn device_settings_payload(command: &str) -> Result<String, String> {
    if !command.starts_with("DEVICE:") {
        return Err("device settings command must start with DEVICE:".to_string());
    }
    if command.contains('\r') || command.contains('\n') {
        return Err("device settings command must be a single line".to_string());
    }
    Ok(format!("{command}\n"))
}

pub fn send_device_settings_command_via_active_capture_only(
    command: &str,
    timeout: Duration,
    label: &str,
) -> Result<(), String> {
    let payload = device_settings_payload(command)?;
    let payload_len = payload.as_bytes().len();
    if payload_len >= 64 || !device_settings_command_allows_active_capture(command) {
        return Err(format!(
            "{label} command is not eligible for active Listener BLE audio control"
        ));
    }
    match send_audio_control_via_active_capture(payload.as_bytes(), timeout, label) {
        Some(result) => result,
        None => Err(format!(
            "{label} active Listener BLE audio control is not ready"
        )),
    }
}

fn send_device_settings_command_with_transport(
    command: &str,
    timeout: Duration,
) -> Result<DeviceSettingsCommandTransport, String> {
    let payload = device_settings_payload(command)?;
    let payload_len = payload.as_bytes().len();
    let mut active_capture_error: Option<String> = None;
    let ble_name_target = device_settings_command_ble_name_target(command);
    if let Some(target_name) = ble_name_target.as_deref() {
        let _ = remember_current_bluetooth_target_address_for_name(
            target_name,
            timeout,
            "device settings BLE rename",
        );
    }

    if payload_len < 64 && device_settings_command_allows_active_capture(command) {
        if let Some(result) =
            send_audio_control_via_active_capture(payload.as_bytes(), timeout, "device settings")
        {
            match result {
                Ok(()) => {
                    log::info!("[embedded-ble] device settings command sent via active capture");
                    return Ok(DeviceSettingsCommandTransport::ActiveCapture);
                }
                Err(err) if is_transient_audio_control_write_error(&err) => {
                    log::warn!(
                        "[embedded-ble] active device settings write failed with transient error; trying USB serial/fresh GATT fallback: {err}"
                    );
                    active_capture_error = Some(err);
                }
                Err(err) => {
                    log::warn!(
                        "[embedded-ble] active device settings write failed; trying USB serial/fresh GATT fallback: {err}"
                    );
                    active_capture_error = Some(err);
                }
            }
        }
    }

    let serial_result = send_device_settings_via_usb_serial(command, timeout);
    match &serial_result {
        Ok(()) => {
            log::info!("[embedded-ble] device settings command acknowledged via USB serial");
            return Ok(DeviceSettingsCommandTransport::UsbSerial);
        }
        Err(err) if err.is_firmware_rejection() => return Err(err.to_string()),
        Err(err) => {
            log::warn!(
                "[embedded-ble] device settings USB serial path unavailable; trying BLE control: {err}"
            );
        }
    }

    if payload_len >= 64 {
        return Err(format!(
            "device settings command is too long for BLE control characteristic: {} bytes (max 63 including newline); USB serial fallback failed: {}",
            payload_len,
            serial_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "not attempted".to_string())
        ));
    }

    let _fresh_guard = BleFreshGattGuard::enter("device settings")?;
    let target = open_audio_control_target_with_retry("device settings").map_err(|err| {
        format!(
            "{err}; active BLE fallback failed: {}; USB serial fallback failed: {}",
            active_capture_error.as_deref().unwrap_or("not attempted"),
            serial_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "not attempted".to_string())
        )
    })?;
    write_gatt_value_with_timeout(
        &target.control,
        payload.as_bytes(),
        GattWriteOption::WriteWithResponse,
        timeout,
        "device settings",
    )
    .map_err(|err| {
        format!(
            "{err}; active BLE fallback failed: {}; USB serial fallback failed: {}",
            active_capture_error.as_deref().unwrap_or("not attempted"),
            serial_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "not attempted".to_string())
        )
    })?;
    log::info!("[embedded-ble] device settings command sent");
    Ok(DeviceSettingsCommandTransport::FreshGatt)
}

pub fn send_device_settings_command(command: &str, timeout: Duration) -> Result<(), String> {
    send_device_settings_command_with_transport(command, timeout).map(|_| ())
}

pub fn apply_pending_ble_name(timeout: Duration) -> Result<DeviceSettingsCommandTransport, String> {
    if !has_active_runtime_bluetooth_target_address(Instant::now()) {
        let target_name = effective_bluetooth_target_name(None);
        let _ = remember_current_bluetooth_target_address_for_name(
            &target_name,
            timeout,
            "device settings BLE name apply",
        );
    }
    send_device_settings_command_with_transport("DEVICE:APPLY_BLE_NAME", timeout)
}

pub fn send_status_led_command(command: &str, timeout: Duration) -> Result<(), String> {
    let command = command.strip_prefix('~').unwrap_or(command);
    if !command.starts_with("LED:") {
        return Err("status LED command must start with LED:".to_string());
    }
    if command.contains('\r') || command.contains('\n') {
        return Err("status LED command must be a single line".to_string());
    }

    let payload = format!("{command}\n");
    let payload_len = payload.as_bytes().len();
    let mut active_capture_error: Option<String> = None;

    if payload_len < 64 {
        if let Some(result) =
            send_audio_control_via_active_capture(payload.as_bytes(), timeout, "status LED")
        {
            match result {
                Ok(()) => {
                    log::info!("[embedded-ble] status LED command sent via active capture");
                    return Ok(());
                }
                Err(err) => {
                    log::warn!(
                        "[embedded-ble] active status LED write failed; trying USB serial/fresh GATT fallback: {err}"
                    );
                    active_capture_error = Some(err);
                }
            }
        }
    }

    let serial_result = send_control_command_via_usb_serial(command, timeout);
    match &serial_result {
        Ok(()) => {
            log::info!("[embedded-ble] status LED command acknowledged via USB serial");
            return Ok(());
        }
        Err(err) => {
            log::warn!(
                "[embedded-ble] status LED USB serial path unavailable; trying BLE control: {err}"
            );
        }
    }

    if payload_len >= 64 {
        return Err(format!(
            "status LED command is too long for BLE control characteristic: {} bytes (max 63 including newline); USB serial fallback failed: {}",
            payload_len,
            serial_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "not attempted".to_string())
        ));
    }

    let _fresh_guard = BleFreshGattGuard::enter("status LED")?;
    let target = open_audio_control_target_with_retry("status LED").map_err(|err| {
        format!(
            "{err}; active BLE fallback failed: {}; USB serial fallback failed: {}",
            active_capture_error.as_deref().unwrap_or("not attempted"),
            serial_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "not attempted".to_string())
        )
    })?;
    write_audio_control_value_with_timeout(
        &target.control,
        payload.as_bytes(),
        timeout,
        "status LED",
    )
    .map_err(|err| {
        format!(
            "{err}; active BLE fallback failed: {}; USB serial fallback failed: {}",
            active_capture_error.as_deref().unwrap_or("not attempted"),
            serial_result
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_else(|| "not attempted".to_string())
        )
    })?;
    log::info!("[embedded-ble] status LED command sent");
    Ok(())
}

#[cfg(test)]
pub fn read_status_led_brightness_status(timeout: Duration) -> Result<String, String> {
    exchange_status_led_via_usb_serial(
        "LED:STATUS detail=brightness",
        "~LED:STATUS detail=brightness",
        timeout,
    )
    .map_err(|err| format!("USB serial status LED brightness refresh failed: {err}"))
}

fn device_settings_command_allows_active_capture(command: &str) -> bool {
    !device_settings_command_updates_ble_name(command)
}

fn device_settings_command_updates_ble_name(command: &str) -> bool {
    let Some(arguments) = command.strip_prefix("DEVICE:SET ") else {
        return false;
    };
    arguments
        .split_ascii_whitespace()
        .any(device_settings_token_updates_ble_name)
}

fn device_settings_command_ble_name_target(command: &str) -> Option<String> {
    let arguments = command.strip_prefix("DEVICE:SET ")?;
    arguments
        .split_ascii_whitespace()
        .find_map(|token| {
            token
                .strip_prefix("ble_name=")
                .or_else(|| token.strip_prefix("name="))
        })
        .and_then(normalize_bluetooth_target_name)
}

fn device_settings_token_updates_ble_name(token: &str) -> bool {
    token.starts_with("ble_name=") || token.starts_with("name=")
}

pub fn read_device_settings_status(
    timeout: Duration,
) -> Result<crate::embedded_ble::DeviceSettingsStatus, String> {
    let line = exchange_device_settings_via_usb_serial("DEVICE:SETTINGS", timeout)
        .map_err(|err| format!("USB serial device settings refresh failed: {err}"))?;
    parse_device_settings_status_line(&line)
}

#[derive(Debug, Clone)]
enum DeviceSettingsSerialError {
    Unavailable(String),
    Transport(String),
    FirmwareRejected(String),
}

impl DeviceSettingsSerialError {
    fn is_firmware_rejection(&self) -> bool {
        matches!(self, Self::FirmwareRejected(_))
    }
}

impl fmt::Display for DeviceSettingsSerialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(message)
            | Self::Transport(message)
            | Self::FirmwareRejected(message) => formatter.write_str(message),
        }
    }
}

fn send_device_settings_via_usb_serial(
    command: &str,
    timeout: Duration,
) -> Result<(), DeviceSettingsSerialError> {
    exchange_device_settings_via_usb_serial(command, timeout).map(|_| ())
}

fn send_control_command_via_usb_serial(
    command: &str,
    timeout: Duration,
) -> Result<(), DeviceSettingsSerialError> {
    let ports = serialport::available_ports().map_err(|err| {
        DeviceSettingsSerialError::Unavailable(format!("USB serial port enumeration failed: {err}"))
    })?;
    let candidates = listener_usb_serial_candidates(&ports);
    if candidates.is_empty() {
        return Err(DeviceSettingsSerialError::Unavailable(
            "no Listener USB serial port found".to_string(),
        ));
    }

    let mut errors = Vec::new();
    for port in candidates {
        match send_control_command_via_serial_port(&port.port_name, command, timeout) {
            Ok(()) => return Ok(()),
            Err(err) => errors.push(format!("{}: {err}", port.port_name)),
        }
    }

    Err(DeviceSettingsSerialError::Transport(format!(
        "all Listener USB serial candidates failed: {}",
        errors.join("; ")
    )))
}

fn send_recovery_control_command_via_usb_serial(
    command: &str,
    timeout: Duration,
) -> Result<(), DeviceSettingsSerialError> {
    let ports = serialport::available_ports().map_err(|err| {
        DeviceSettingsSerialError::Unavailable(format!("USB serial port enumeration failed: {err}"))
    })?;
    let candidates = listener_usb_serial_candidates(&ports);
    if candidates.is_empty() {
        return Err(DeviceSettingsSerialError::Unavailable(
            "no Listener USB serial port found".to_string(),
        ));
    }

    let mut errors = Vec::new();
    for port in candidates {
        match send_recovery_control_command_via_serial_port(&port.port_name, command, timeout) {
            Ok(()) => return Ok(()),
            Err(err) => errors.push(format!("{}: {err}", port.port_name)),
        }
    }

    Err(DeviceSettingsSerialError::Transport(format!(
        "all Listener USB serial candidates failed: {}",
        errors.join("; ")
    )))
}

#[cfg(test)]
fn exchange_status_led_via_usb_serial(
    command: &str,
    expected_fragment: &str,
    timeout: Duration,
) -> Result<String, DeviceSettingsSerialError> {
    let ports = serialport::available_ports().map_err(|err| {
        DeviceSettingsSerialError::Unavailable(format!("USB serial port enumeration failed: {err}"))
    })?;
    let candidates = listener_usb_serial_candidates(&ports);
    if candidates.is_empty() {
        return Err(DeviceSettingsSerialError::Unavailable(
            "no Listener USB serial port found".to_string(),
        ));
    }

    let mut errors = Vec::new();
    for port in candidates {
        match exchange_status_led_via_serial_port(
            &port.port_name,
            command,
            expected_fragment,
            timeout,
        ) {
            Ok(line) => return Ok(line),
            Err(err) if err.is_firmware_rejection() => return Err(err),
            Err(err) => errors.push(format!("{}: {err}", port.port_name)),
        }
    }

    Err(DeviceSettingsSerialError::Transport(format!(
        "all Listener USB serial candidates failed: {}",
        errors.join("; ")
    )))
}

fn exchange_device_settings_via_usb_serial(
    command: &str,
    timeout: Duration,
) -> Result<String, DeviceSettingsSerialError> {
    let ports = serialport::available_ports().map_err(|err| {
        DeviceSettingsSerialError::Unavailable(format!("USB serial port enumeration failed: {err}"))
    })?;
    let candidates = listener_usb_serial_candidates(&ports);
    if candidates.is_empty() {
        return Err(DeviceSettingsSerialError::Unavailable(
            "no Listener USB serial port found".to_string(),
        ));
    }

    let mut errors = Vec::new();
    for port in candidates {
        match exchange_device_settings_via_serial_port(&port.port_name, command, timeout) {
            Ok(line) => return Ok(line),
            Err(err) if err.is_firmware_rejection() => return Err(err),
            Err(err) => errors.push(format!("{}: {err}", port.port_name)),
        }
    }

    Err(DeviceSettingsSerialError::Transport(format!(
        "all Listener USB serial candidates failed: {}",
        errors.join("; ")
    )))
}

pub(super) fn listener_usb_serial_candidates(ports: &[SerialPortInfo]) -> Vec<SerialPortInfo> {
    let mut candidates: Vec<SerialPortInfo> = ports
        .iter()
        .filter(|port| is_listener_usb_serial_candidate(port))
        .cloned()
        .collect();
    candidates.sort_by(|left, right| left.port_name.cmp(&right.port_name));
    candidates
}

fn is_listener_usb_serial_candidate(port: &SerialPortInfo) -> bool {
    let SerialPortType::UsbPort(usb) = &port.port_type else {
        return false;
    };
    let text = listener_usb_serial_identity_text(port, usb);
    if text.contains("stlink")
        || text.contains("st-link")
        || text.contains("stmicroelectronics")
        || text.contains("nucleo")
        || text.contains("wb55")
    {
        return false;
    }
    if usb.vid == 0x303a {
        return true;
    }
    if usb.vid == 0x10c4 || usb.vid == 0x1a86 {
        return text.contains("listener")
            || text.contains("espressif")
            || text.contains("esp32")
            || text.contains("usb jtag")
            || text.contains("usb-serial")
            || text.contains("usb serial")
            || text.contains("cp210")
            || text.contains("ch340");
    }
    text.contains("listener")
        || text.contains("espressif")
        || text.contains("esp32")
        || text.contains("usb jtag")
        || text.contains("usb-serial")
        || text.contains("usb serial")
        || text.contains("cp210")
        || text.contains("ch340")
}

fn listener_usb_serial_identity_text(
    port: &SerialPortInfo,
    usb: &serialport::UsbPortInfo,
) -> String {
    format!(
        "{} {} {} {}",
        port.port_name,
        usb.manufacturer.as_deref().unwrap_or_default(),
        usb.product.as_deref().unwrap_or_default(),
        usb.serial_number.as_deref().unwrap_or_default()
    )
    .to_ascii_lowercase()
}

fn exchange_device_settings_via_serial_port(
    port_name: &str,
    command: &str,
    timeout: Duration,
) -> Result<String, DeviceSettingsSerialError> {
    let serial_timeout = Duration::from_millis(120);
    let mut port = serialport::new(port_name, DEVICE_SETTINGS_SERIAL_BAUD_RATE)
        .dtr_on_open(false)
        .timeout(serial_timeout)
        .open()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("open failed: {err}")))?;
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);

    drain_serial_input_until_quiet(
        &mut *port,
        DEVICE_SETTINGS_SERIAL_DRAIN_MAX_DURATION,
        DEVICE_SETTINGS_SERIAL_DRAIN_QUIET_DURATION,
    );
    let payload = format!("~{command}\n");
    port.write_all(payload.as_bytes())
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("write failed: {err}")))?;
    port.flush()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("flush failed: {err}")))?;

    let deadline = Instant::now() + timeout.max(Duration::from_secs(2));
    let mut response = String::new();
    let mut read_buf = [0_u8; DEVICE_SETTINGS_SERIAL_READ_CHUNK_BYTES];
    while Instant::now() < deadline {
        match port.read(&mut read_buf) {
            Ok(count) if count > 0 => {
                response.push_str(&String::from_utf8_lossy(&read_buf[..count]));
                if let Some(line) = response.lines().find(|line| line.contains("~DEVICE:ERROR")) {
                    return Err(DeviceSettingsSerialError::FirmwareRejected(format!(
                        "firmware rejected device settings command: {line}"
                    )));
                }
                if let Some(line) = complete_device_settings_ok_line(&response) {
                    return Ok(line);
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(err) => {
                return Err(DeviceSettingsSerialError::Transport(format!(
                    "read failed: {err}"
                )));
            }
        }
    }

    let tail = response_tail(&response, 320);
    Err(DeviceSettingsSerialError::Transport(format!(
        "timed out waiting for ~DEVICE:SETTINGS result=OK; received={tail:?}"
    )))
}

fn send_control_command_via_serial_port(
    port_name: &str,
    command: &str,
    timeout: Duration,
) -> Result<(), DeviceSettingsSerialError> {
    let serial_timeout = Duration::from_millis(120);
    let mut port = serialport::new(port_name, DEVICE_SETTINGS_SERIAL_BAUD_RATE)
        .dtr_on_open(false)
        .timeout(serial_timeout)
        .open()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("open failed: {err}")))?;
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);

    drain_serial_input_until_quiet(
        &mut *port,
        DEVICE_SETTINGS_SERIAL_DRAIN_MAX_DURATION,
        DEVICE_SETTINGS_SERIAL_DRAIN_QUIET_DURATION,
    );
    let payload = format!("~{command}\n");
    port.write_all(payload.as_bytes())
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("write failed: {err}")))?;
    port.flush()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("flush failed: {err}")))?;
    std::thread::sleep(timeout.min(Duration::from_millis(500)));
    Ok(())
}

fn send_recovery_control_command_via_serial_port(
    port_name: &str,
    command: &str,
    timeout: Duration,
) -> Result<(), DeviceSettingsSerialError> {
    let serial_timeout = Duration::from_millis(120);
    let mut port = serialport::new(port_name, DEVICE_SETTINGS_SERIAL_BAUD_RATE)
        .dtr_on_open(false)
        .timeout(serial_timeout)
        .open()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("open failed: {err}")))?;
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);

    drain_serial_input_until_quiet(
        &mut *port,
        RECOVERY_CONTROL_SERIAL_DRAIN_MAX_DURATION,
        RECOVERY_CONTROL_SERIAL_DRAIN_QUIET_DURATION,
    );
    let payload = format!("~{command}\n");
    port.write_all(payload.as_bytes())
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("write failed: {err}")))?;
    port.flush()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("flush failed: {err}")))?;
    let ack_budget = timeout
        .min(RECOVERY_CONTROL_SERIAL_ACK_MAX_DURATION)
        .max(RECOVERY_CONTROL_SERIAL_ACK_MIN_DURATION);
    let deadline = Instant::now() + ack_budget;
    let mut response = String::new();
    let mut read_buf = [0_u8; DEVICE_SETTINGS_SERIAL_READ_CHUNK_BYTES];
    while Instant::now() < deadline {
        match port.read(&mut read_buf) {
            Ok(count) if count > 0 => {
                response.push_str(&String::from_utf8_lossy(&read_buf[..count]));
                if let Some(result) = complete_recovery_control_result(&response, command) {
                    if result == "OK" {
                        return Ok(());
                    }
                    return Err(DeviceSettingsSerialError::FirmwareRejected(format!(
                        "firmware rejected recovery command {command}: {result}"
                    )));
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(err) => {
                return Err(DeviceSettingsSerialError::Transport(format!(
                    "read failed: {err}"
                )));
            }
        }
    }

    let tail = response_tail(&response, 320);
    Err(DeviceSettingsSerialError::Transport(format!(
        "timed out waiting for exact firmware recovery result command={command}; received={tail:?}"
    )))
}

fn complete_recovery_control_result(response: &str, expected_command: &str) -> Option<String> {
    response.lines().find_map(|line| {
        let fields = line.trim().strip_prefix("~VREC:RESULT ")?;
        let mut command = None;
        let mut result = None;
        for field in fields.split_ascii_whitespace() {
            if let Some(value) = field.strip_prefix("command=") {
                command = Some(value);
            } else if let Some(value) = field.strip_prefix("result=") {
                result = Some(value);
            }
        }
        (command == Some(expected_command)).then(|| result.map(str::to_string))?
    })
}

#[cfg(test)]
fn exchange_status_led_via_serial_port(
    port_name: &str,
    command: &str,
    expected_fragment: &str,
    timeout: Duration,
) -> Result<String, DeviceSettingsSerialError> {
    let serial_timeout = Duration::from_millis(120);
    let mut port = serialport::new(port_name, DEVICE_SETTINGS_SERIAL_BAUD_RATE)
        .dtr_on_open(false)
        .timeout(serial_timeout)
        .open()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("open failed: {err}")))?;
    let _ = port.write_data_terminal_ready(false);
    let _ = port.write_request_to_send(false);

    drain_serial_input_until_quiet(
        &mut *port,
        DEVICE_SETTINGS_SERIAL_DRAIN_MAX_DURATION,
        DEVICE_SETTINGS_SERIAL_DRAIN_QUIET_DURATION,
    );
    let payload = format!("~{command}\n");
    port.write_all(payload.as_bytes())
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("write failed: {err}")))?;
    port.flush()
        .map_err(|err| DeviceSettingsSerialError::Transport(format!("flush failed: {err}")))?;

    let deadline = Instant::now() + timeout.max(Duration::from_secs(2));
    let mut response = String::new();
    let mut read_buf = [0_u8; DEVICE_SETTINGS_SERIAL_READ_CHUNK_BYTES];
    while Instant::now() < deadline {
        match port.read(&mut read_buf) {
            Ok(count) if count > 0 => {
                response.push_str(&String::from_utf8_lossy(&read_buf[..count]));
                if let Some(line) = response.lines().find(|line| line.contains("~LED:ERROR")) {
                    return Err(DeviceSettingsSerialError::FirmwareRejected(format!(
                        "firmware rejected status LED command: {line}"
                    )));
                }
                if let Some(line) = complete_status_led_line(&response, expected_fragment) {
                    return Ok(line);
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(err) => {
                return Err(DeviceSettingsSerialError::Transport(format!(
                    "read failed: {err}"
                )));
            }
        }
    }

    let tail = response_tail(&response, 320);
    Err(DeviceSettingsSerialError::Transport(format!(
        "timed out waiting for {expected_fragment}; received={tail:?}"
    )))
}

fn drain_serial_input_until_quiet(
    port: &mut dyn serialport::SerialPort,
    max_duration: Duration,
    quiet_duration: Duration,
) {
    let deadline = Instant::now() + max_duration;
    let mut quiet_since = Instant::now();
    let mut drained_bytes = 0_usize;
    let mut read_buf = [0_u8; DEVICE_SETTINGS_SERIAL_READ_CHUNK_BYTES];
    while Instant::now() < deadline {
        match port.read(&mut read_buf) {
            Ok(0) => {}
            Ok(count) => {
                drained_bytes = drained_bytes.saturating_add(count);
                quiet_since = Instant::now();
            }
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
                if quiet_since.elapsed() >= quiet_duration {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if drained_bytes > 0 {
        log::debug!("[embedded-ble] drained {drained_bytes} stale USB serial bytes before command");
    }
}

fn response_tail(response: &str, max_chars: usize) -> String {
    let mut tail: Vec<char> = response.chars().rev().take(max_chars).collect();
    tail.reverse();
    tail.into_iter().collect()
}

fn complete_device_settings_ok_line(response: &str) -> Option<String> {
    let mut lines: Vec<&str> = response.split('\n').collect();
    if !response.ends_with('\n') {
        let _ = lines.pop();
    }
    lines
        .into_iter()
        .map(str::trim)
        .find(|line| line.contains("~DEVICE:SETTINGS") && line.contains(" result=OK"))
        .map(ToString::to_string)
}

#[cfg(test)]
fn complete_status_led_line(response: &str, expected_fragment: &str) -> Option<String> {
    let mut lines: Vec<&str> = response.split('\n').collect();
    if !response.ends_with('\n') {
        let _ = lines.pop();
    }
    lines
        .into_iter()
        .map(str::trim)
        .find(|line| line.contains(expected_fragment))
        .map(ToString::to_string)
}

pub(super) fn parse_device_settings_status_line(
    line: &str,
) -> Result<crate::embedded_ble::DeviceSettingsStatus, String> {
    if !line.contains("~DEVICE:SETTINGS") {
        return Err(format!(
            "device settings refresh returned unexpected line: {line}"
        ));
    }
    let fields = parse_device_settings_fields(line);
    let external_power_present = parse_bool_field(&fields, "external_power_present")?;
    let usb_power_present = parse_bool_field(&fields, "usb_power_present")?;
    let charging = parse_bool_field(&fields, "charging")?;
    let charge_full = parse_bool_field(&fields, "charge_full")?;
    // Both serial and compact BLE snapshots carry these flags. Compact BLE
    // intentionally omits the redundant active_power string.
    let externally_powered = external_power_present || usb_power_present || charging || charge_full;
    let default_brightness = crate::types::DEFAULT_DEVICE_LED_ZONE_BRIGHTNESS_PERCENT;
    let plugged_brightness_percent =
        optional_u8_field(&fields, "plugged_brightness").unwrap_or(default_brightness);
    let battery_brightness_percent =
        optional_u8_field(&fields, "battery_brightness").unwrap_or(plugged_brightness_percent);
    let brightness_percent = optional_u8_field(&fields, "active_brightness").unwrap_or_else(|| {
        if externally_powered {
            plugged_brightness_percent
        } else {
            battery_brightness_percent
        }
    });
    let led_zone_brightness_supported = fields.contains_key("led_status")
        || fields.contains_key("led_key")
        || fields.contains_key("led_ec11")
        || fields.contains_key("led_edge");
    let compact_set_supported = optional_bool_field(&fields, "compact_set").unwrap_or(false);
    let default_status_brightness = crate::types::DEFAULT_DEVICE_STATUS_LED_BRIGHTNESS_PERCENT;
    let default_key_brightness = crate::types::DEFAULT_DEVICE_KEY_LED_BRIGHTNESS_PERCENT;
    let default_zone_brightness = crate::types::DEFAULT_DEVICE_LED_ZONE_BRIGHTNESS_PERCENT;
    let status_led_brightness_percent =
        optional_u8_field(&fields, "led_status").unwrap_or(default_status_brightness);
    let key_led_brightness_percent =
        optional_u8_field(&fields, "led_key").unwrap_or(default_key_brightness);
    let knob_led_brightness_percent =
        optional_u8_field(&fields, "led_ec11").unwrap_or(default_zone_brightness);
    let edge_led_brightness_percent =
        optional_u8_field(&fields, "led_edge").unwrap_or(default_zone_brightness);
    let legacy_low_power_idle_minutes =
        optional_u32_field(&fields, "low_power_idle_ms").map(low_power_minutes_from_ms);
    let plugged_low_power_idle_minutes = optional_u32_field(&fields, "plugged_low_power_idle_ms")
        .or_else(|| optional_minutes_field(&fields, "plugged_low_power_idle_minutes"))
        .map(low_power_minutes_from_ms)
        .unwrap_or_else(|| {
            legacy_low_power_idle_minutes
                .unwrap_or(crate::types::DEFAULT_DEVICE_PLUGGED_LOW_POWER_IDLE_MINUTES)
        });
    let battery_low_power_idle_minutes = optional_u32_field(&fields, "battery_low_power_idle_ms")
        .or_else(|| optional_minutes_field(&fields, "battery_low_power_idle_minutes"))
        .map(low_power_minutes_from_ms)
        .unwrap_or_else(|| {
            legacy_low_power_idle_minutes
                .unwrap_or(crate::types::DEFAULT_DEVICE_LOW_POWER_IDLE_MINUTES)
        });
    let plugged_low_power_enabled = optional_bool_field(&fields, "plugged_low_power_enabled")
        .unwrap_or_else(|| {
            if legacy_low_power_idle_minutes.is_some()
                || fields.contains_key("plugged_low_power_idle_ms")
                || fields.contains_key("plugged_low_power_idle_minutes")
                || fields.contains_key("battery_low_power_idle_ms")
                || fields.contains_key("battery_low_power_idle_minutes")
            {
                false
            } else {
                crate::types::DEFAULT_DEVICE_PLUGGED_LOW_POWER_ENABLED
            }
        });
    let voice_auto_start_enabled =
        optional_bool_field(&fields, "voice_auto_start").unwrap_or(false);
    let voice_auto_stop_enabled = optional_bool_field(&fields, "voice_auto_stop").unwrap_or(false);
    let legacy_auto_shutdown_minutes = optional_u32_field(&fields, "auto_shutdown_ms")
        .map(auto_shutdown_minutes_from_ms)
        .unwrap_or(crate::types::DEFAULT_DEVICE_BATTERY_AUTO_SHUTDOWN_MINUTES);
    let plugged_auto_shutdown_minutes = optional_u32_field(&fields, "plugged_auto_shutdown_ms")
        .or_else(|| optional_minutes_field(&fields, "plugged_auto_shutdown_minutes"))
        .map(auto_shutdown_minutes_from_ms)
        .unwrap_or(0);
    let battery_auto_shutdown_minutes = optional_u32_field(&fields, "battery_auto_shutdown_ms")
        .or_else(|| optional_minutes_field(&fields, "battery_auto_shutdown_minutes"))
        .map(auto_shutdown_minutes_from_ms)
        .unwrap_or(legacy_auto_shutdown_minutes);
    let low_power_idle_minutes =
        if externally_powered {
            plugged_low_power_idle_minutes
        } else {
            battery_low_power_idle_minutes
        };
    Ok(crate::embedded_ble::DeviceSettingsStatus {
        brightness_percent,
        plugged_brightness_percent,
        battery_brightness_percent,
        status_led_brightness_percent,
        key_led_brightness_percent,
        knob_led_brightness_percent,
        edge_led_brightness_percent,
        led_zone_brightness_supported,
        compact_set_supported,
        low_power_idle_minutes,
        plugged_low_power_idle_minutes,
        battery_low_power_idle_minutes,
        plugged_low_power_enabled,
        voice_auto_start_enabled,
        voice_auto_stop_enabled,
        plugged_auto_shutdown_minutes,
        battery_auto_shutdown_minutes,
        settings_revision: optional_u32_field(&fields, "settings_revision").unwrap_or(0),
        knob_rotation_action: require_field(&fields, "knob_rotation")?.to_string(),
        ble_name: require_field(&fields, "ble_name")?.to_string(),
        ble_name_pending_restart: parse_bool_field(&fields, "ble_name_pending")?,
        external_power_present,
        usb_power_present,
        charging,
        charge_full,
        raw_line: line.trim().to_string(),
    })
}

fn parse_device_settings_fields(line: &str) -> std::collections::HashMap<String, String> {
    let mut fields = std::collections::HashMap::new();
    let mut cursor = 0;
    let chars: Vec<char> = line.chars().collect();
    while cursor < chars.len() {
        while cursor < chars.len() && chars[cursor].is_whitespace() {
            cursor += 1;
        }
        let key_start = cursor;
        while cursor < chars.len()
            && (chars[cursor].is_ascii_alphanumeric() || chars[cursor] == '_')
        {
            cursor += 1;
        }
        if key_start == cursor || cursor >= chars.len() || chars[cursor] != '=' {
            cursor += 1;
            continue;
        }
        let key: String = chars[key_start..cursor].iter().collect();
        cursor += 1;
        let value = if cursor < chars.len() && chars[cursor] == '"' {
            cursor += 1;
            let value_start = cursor;
            while cursor < chars.len() && chars[cursor] != '"' {
                cursor += 1;
            }
            let value: String = chars[value_start..cursor].iter().collect();
            if cursor < chars.len() {
                cursor += 1;
            }
            value
        } else {
            let value_start = cursor;
            while cursor < chars.len() && !chars[cursor].is_whitespace() {
                cursor += 1;
            }
            chars[value_start..cursor].iter().collect()
        };
        fields.insert(key, value);
    }
    fields
}

fn require_field<'a>(
    fields: &'a std::collections::HashMap<String, String>,
    key: &str,
) -> Result<&'a str, String> {
    fields
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| format!("device settings status missing {key}"))
}

fn parse_u32_field(
    fields: &std::collections::HashMap<String, String>,
    key: &str,
) -> Result<u32, String> {
    require_field(fields, key)?
        .parse::<u32>()
        .map_err(|err| format!("device settings field {key} is not u32: {err}"))
}

fn optional_u8_field(fields: &std::collections::HashMap<String, String>, key: &str) -> Option<u8> {
    fields.get(key)?.parse::<u8>().ok()
}

fn optional_u32_field(
    fields: &std::collections::HashMap<String, String>,
    key: &str,
) -> Option<u32> {
    fields.get(key)?.parse::<u32>().ok()
}

fn optional_minutes_field(
    fields: &std::collections::HashMap<String, String>,
    key: &str,
) -> Option<u32> {
    fields
        .get(key)?
        .parse::<u32>()
        .ok()
        .map(|minutes| minutes.saturating_mul(60_000))
}

fn low_power_minutes_from_ms(ms: u32) -> u32 {
    minutes_from_ms_floor(ms, crate::types::MAX_DEVICE_LOW_POWER_IDLE_MINUTES)
}

fn auto_shutdown_minutes_from_ms(ms: u32) -> u32 {
    minutes_from_ms_floor(ms, crate::types::MAX_DEVICE_BATTERY_AUTO_SHUTDOWN_MINUTES)
}

fn minutes_from_ms_floor(ms: u32, max_minutes: u32) -> u32 {
    if ms == 0 {
        0
    } else {
        ms.checked_div(60_000).unwrap_or(0).clamp(1, max_minutes)
    }
}

fn parse_bool_field(
    fields: &std::collections::HashMap<String, String>,
    key: &str,
) -> Result<bool, String> {
    match require_field(fields, key)? {
        "0" => Ok(false),
        "1" => Ok(true),
        value => Err(format!("device settings field {key} is not bool: {value}")),
    }
}

fn optional_bool_field(
    fields: &std::collections::HashMap<String, String>,
    key: &str,
) -> Option<bool> {
    match fields.get(key)?.as_str() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

include!("capture_events.rs");

pub(super) fn collector_has_active_recoverable_session(
    collector: &crate::embedded_audio::SessionCollector,
) -> bool {
    crate::embedded_audio::transport_v1::has_active_recoverable_session(collector)
}

#[derive(Debug, PartialEq, Eq)]
enum TypeHeartbeatPollDecision {
    Pending,
    ReadResult,
    Failed(&'static str),
}

fn type_heartbeat_poll_decision(
    status: windows::Foundation::AsyncStatus,
    elapsed: Duration,
) -> TypeHeartbeatPollDecision {
    use windows::Foundation::AsyncStatus;
    match status {
        AsyncStatus::Completed => TypeHeartbeatPollDecision::ReadResult,
        AsyncStatus::Error => TypeHeartbeatPollDecision::Failed("async error"),
        AsyncStatus::Canceled => TypeHeartbeatPollDecision::Failed("async cancelled"),
        AsyncStatus::Started if elapsed < TYPE_HEARTBEAT_WRITE_TIMEOUT => {
            TypeHeartbeatPollDecision::Pending
        }
        AsyncStatus::Started => TypeHeartbeatPollDecision::Failed("write timed out"),
        _ => TypeHeartbeatPollDecision::Failed("unknown async status"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BackgroundTypeControlKind {
    Heartbeat,
    HeartbeatRecheck,
    LosslessRecovery,
}

impl BackgroundTypeControlKind {
    fn command(self) -> &'static [u8] {
        match self {
            Self::Heartbeat | Self::HeartbeatRecheck => b"TYPE:HB\n",
            Self::LosslessRecovery => b"TYPE:AUDIO:LOSSLESS_RICE:3\n",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Heartbeat => "Type heartbeat",
            Self::HeartbeatRecheck => "Type heartbeat recheck",
            Self::LosslessRecovery => "Type lossless audio capability recovery",
        }
    }
}

struct PendingTypeHeartbeat {
    operation: IAsyncOperation<GattCommunicationStatus>,
    started_at: Instant,
    kind: BackgroundTypeControlKind,
}

impl PendingTypeHeartbeat {
    fn poll(&self) -> Option<Result<(), String>> {
        let status = match self.operation.Status() {
            Ok(status) => status,
            Err(err) => return Some(Err(format!("{} status failed: {err}", self.kind.label()))),
        };
        match type_heartbeat_poll_decision(status, self.started_at.elapsed()) {
            TypeHeartbeatPollDecision::Pending => None,
            TypeHeartbeatPollDecision::ReadResult => Some(
                self.operation.GetResults()
                    .map_err(|err| format!("{} result failed: {err}", self.kind.label()))
                    .and_then(|status| {
                        if status == GattCommunicationStatus::Success {
                            Ok(())
                        } else {
                            Err(format!("{} write returned status={status:?}", self.kind.label()))
                        }
                    }),
            ),
            TypeHeartbeatPollDecision::Failed(reason) => {
                Some(Err(format!(
                    "{} {reason} (async_status={status:?}, elapsed_ms={})",
                    self.kind.label(),
                    self.started_at.elapsed().as_millis(),
                )))
            }
        }
    }
}

impl Drop for PendingTypeHeartbeat {
    fn drop(&mut self) {
        let _ = self.operation.Cancel();
        let _ = self.operation.Close();
    }
}

fn type_heartbeat_enabled_for_terminal_behavior(
    terminal_behavior: CaptureTerminalBehavior,
) -> bool {
    // One-shot captures only need the initial TYPE:READY command. Repeating
    // TYPE:HB while the app is doing ASR/cleanup has proven to destabilize
    // Keep back-to-back hardware A1/A2 sessions from reusing a stale Windows BLE link.
    terminal_behavior == CaptureTerminalBehavior::ContinueListening
}

fn should_restore_lossless_after_heartbeat(
    consecutive_failures: u32,
    active_session: bool,
) -> bool {
    consecutive_failures > 0 && !active_session
}

fn should_refresh_notify_after_link_recovery(
    link_recovered: bool,
    terminal_behavior: CaptureTerminalBehavior,
) -> bool {
    // A Windows GATT target can resume delivering notifications after a physical
    // reconnect while retaining the reconnect's smaller ATT PDU. Preserve the
    // in-flight recording, but never reuse that target for the next recording.
    link_recovered && terminal_behavior == CaptureTerminalBehavior::ContinueListening
}

#[cfg(test)]
pub(super) fn active_capture_recovery_timing_for_test() -> (Duration, Duration) {
    (
        TYPE_HEARTBEAT_INTERVAL,
        ACTIVE_CAPTURE_LINK_RECOVERY_TIMEOUT,
    )
}

#[cfg(test)]
pub(super) fn type_heartbeat_terminal_behavior_matrix_for_test() -> (bool, bool) {
    (
        type_heartbeat_enabled_for_terminal_behavior(CaptureTerminalBehavior::StopCapture),
        type_heartbeat_enabled_for_terminal_behavior(CaptureTerminalBehavior::ContinueListening),
    )
}

#[cfg(test)]
pub(super) fn should_restore_lossless_after_heartbeat_for_test(
    consecutive_failures: u32,
    active_session: bool,
) -> bool {
    should_restore_lossless_after_heartbeat(consecutive_failures, active_session)
}

#[cfg(test)]
fn should_refresh_notify_after_link_recovery_for_test(
    link_recovered: bool,
    terminal_behavior: CaptureTerminalBehavior,
) -> bool {
    should_refresh_notify_after_link_recovery(link_recovered, terminal_behavior)
}

#[cfg(debug_assertions)]
fn register_validation_disconnect_injection_handler(
    capture_id: u64,
    tx: mpsc::Sender<BleCaptureSignal>,
    cancel_requested: Arc<AtomicBool>,
) {
    let Ok(path) = std::env::var("LISTENER_TYPE_BLE_VALIDATION_DISCONNECT_SIGNAL_FILE") else {
        return;
    };
    let path = path.trim().to_string();
    if path.is_empty() {
        return;
    }
    log::warn!(
        "[embedded-ble] capture #{capture_id}: validation disconnect injection armed path={path}"
    );
    let _ = std::thread::Builder::new()
        .name(format!("listener-ble-disconnect-inject-{capture_id}"))
        .spawn(move || {
            let path = std::path::PathBuf::from(path);
            while !cancel_requested.load(Ordering::SeqCst) {
                if path.exists() {
                    log::warn!(
                        "[embedded-ble] capture #{capture_id}: validation disconnect injection triggered"
                    );
                    let _ = tx.send(BleCaptureSignal::Disconnected(
                        "BLE validation injected disconnect through notify wait; transport_not_ready".to_string(),
                    ));
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
}

fn register_device_connection_status_handler(
    capture_id: u64,
    device: &BluetoothLEDevice,
    tx: mpsc::Sender<BleCaptureSignal>,
) -> Option<EventRegistrationToken> {
    if let Ok(status) = device.ConnectionStatus() {
        log::info!("[embedded-ble] capture #{capture_id}: device connection status={status:?}");
        if status == BluetoothConnectionStatus::Disconnected {
            let _ = tx.send(BleCaptureSignal::Disconnected(format!(
                "BLE device connection status changed to Disconnected before notify wait; transport_not_ready"
            )));
        }
    }

    let handler_tx = tx.clone();
    let handler = TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(
        move |sender, _args| {
            if let Some(device) = sender {
                match device.ConnectionStatus() {
                    Ok(status) => {
                        log::info!(
                            "[embedded-ble] capture #{capture_id}: device connection status changed to {status:?}"
                        );
                        if status == BluetoothConnectionStatus::Disconnected {
                            let _ = handler_tx.send(BleCaptureSignal::Disconnected(format!(
                                "BLE device connection status changed to Disconnected; transport_not_ready"
                            )));
                        }
                    }
                    Err(err) => {
                        let _ = handler_tx.send(BleCaptureSignal::Disconnected(format!(
                            "BLE device connection status read failed after status change: {err}; transport_not_ready"
                        )));
                    }
                }
            }
            Ok(())
        },
    );

    match device.ConnectionStatusChanged(&handler) {
        Ok(token) => {
            log::info!(
                "[embedded-ble] capture #{capture_id}: device connection status handler registered"
            );
            Some(token)
        }
        Err(err) => {
            log::warn!(
                "[embedded-ble] capture #{capture_id}: device connection status handler registration failed: {err}"
            );
            None
        }
    }
}

fn register_gatt_session_status_handler(
    capture_id: u64,
    session: &GattSession,
    tx: mpsc::Sender<BleCaptureSignal>,
) -> Option<EventRegistrationToken> {
    if let Ok(status) = session.SessionStatus() {
        log::info!("[embedded-ble] capture #{capture_id}: GATT session status={status:?}");
        if status != GattSessionStatus::Active {
            let _ = tx.send(BleCaptureSignal::GattSessionInactive(format!(
                "BLE GATT session status changed to {status:?} before notify wait"
            )));
        }
    }

    let handler_tx = tx.clone();
    let handler = TypedEventHandler::<GattSession, GattSessionStatusChangedEventArgs>::new(
        move |_sender, args| {
            if let Some(args) = args {
                let status = args.Status().ok();
                let error = args.Error().ok();
                log::info!(
                    "[embedded-ble] capture #{capture_id}: GATT session status changed status={status:?} error={error:?}"
                );
                match status {
                    Some(GattSessionStatus::Active) => {
                        let _ = handler_tx.send(BleCaptureSignal::GattSessionActive);
                    }
                    Some(status) => {
                        let _ = handler_tx.send(BleCaptureSignal::GattSessionInactive(format!(
                            "BLE GATT session status changed to {status:?} error={error:?}"
                        )));
                    }
                    None => {}
                }
            }
            Ok(())
        },
    );

    match session.SessionStatusChanged(&handler) {
        Ok(token) => {
            log::info!(
                "[embedded-ble] capture #{capture_id}: GATT session status handler registered"
            );
            Some(token)
        }
        Err(err) => {
            log::warn!(
                "[embedded-ble] capture #{capture_id}: GATT session status handler registration failed: {err}"
            );
            None
        }
    }
}

struct OtaThroughputPrime {
    request: BluetoothLEPreferredConnectionParametersRequest,
    started_at: Instant,
    closed: AtomicBool,
}

impl OtaThroughputPrime {
    fn close(&self, reason: &str) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let status = self.request.Status().ok();
        let _ = self.request.Close();
        log::info!(
            "[embedded-ble] Listener OTA released WinRT ThroughputOptimized DLE prime reason={reason} status={status:?} held_ms={}",
            self.started_at.elapsed().as_millis()
        );
    }
}

impl Drop for OtaThroughputPrime {
    fn drop(&mut self) {
        self.close("prime_drop");
    }
}

struct OpenListenerOtaV1Target {
    control: GattCharacteristic,
    data: GattCharacteristic,
    /// Optional dual-lane data char; None on older firmware without DATA_B.
    data_b: Option<GattCharacteristic>,
    status: GattCharacteristic,
    data_write_option: GattWriteOption,
    data_chunk_payload_bytes: usize,
    supports_block_deflate: bool,
    service: Option<GattDeviceService>,
    session: Option<GattSession>,
    device: Option<BluetoothLEDevice>,
    throughput_request: Option<OtaThroughputPrime>,
    bluetooth_address: Option<u64>,
}

// Explicit engineering opt-in. Normal installed behavior keeps the Windows
// prime and the response-bearing first-SYNC release contract unchanged.
fn listener_ota_v1_native_interval_trial() -> bool {
    std::env::var("LISTENER_OTA_NATIVE_INTERVAL_TRIAL").as_deref() == Ok("1")
}

fn listener_ota_v1_native_rx_budget_ready(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false; };
    let mut fields = [None; 4];
    for part in text.split(';') {
        let Some((key, value)) = part.split_once('=') else { continue; };
        let index = match key {
            "ota_rx_budget_v1" => 0,
            "ota_rx_octets" => 1,
            "ota_rx_time_us" => 2,
            "ota_rx_phy" => 3,
            _ => continue,
        };
        if fields[index].is_some() { return false; }
        let Ok(value) = value.parse::<u16>() else { return false; };
        fields[index] = Some(value);
    }
    fields[0] == Some(1) && fields[1] == Some(251)
        && fields[2].is_some_and(|us| us >= 1064) && fields[3] == Some(2)
}

struct OtaPreBulkMaintainHandoff {
    session: Option<GattSession>,
}

impl OtaPreBulkMaintainHandoff {
    fn take_from(target: &mut OpenListenerOtaV1Target) -> Self {
        let session = target.session.take();
        if session.is_some() {
            log::info!(
                "[embedded-ble] Listener OTA v1: retained prepare GATT maintain state across secure bulk handoff"
            );
        }
        Self { session }
    }

    fn transfer_to_fresh_target(&mut self, fresh: &OpenListenerOtaV1Target, round: usize) {
        if fresh.session.is_none() {
            log::warn!(
                "[embedded-ble] Listener OTA v1: fresh secure target has no maintained GATT session round={round}; keeping prepare session through transfer"
            );
            return;
        }
        if self.session.take().is_some() {
            // SetMaintainConnection is shared device-session state, not a
            // reference-counted lease. The fresh target already asserted true,
            // so false/Close on the superseded wrapper here can collapse the
            // radio schedule immediately before bulk.
            log::info!(
                "[embedded-ble] Listener OTA v1: fresh secure target assumed GATT maintain ownership round={round}; superseded wrapper released without false/Close"
            );
        }
    }
}

impl Drop for OtaPreBulkMaintainHandoff {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            release_gatt_maintain_request(
                &session,
                "Listener OTA pre-bulk maintain handoff failure",
            );
            release_winrt_bluetooth_object(session);
            log::info!(
                "[embedded-ble] Listener OTA v1: unreplaced prepare GATT maintain state released after handoff failure"
            );
        }
    }
}

struct PreparedListenerOtaV1Characteristics {
    control: GattCharacteristic,
    data: GattCharacteristic,
    data_b: Option<GattCharacteristic>,
    status: GattCharacteristic,
    data_write_option: GattWriteOption,
    data_chunk_payload_bytes: usize,
    supports_block_deflate: bool,
    session: Option<GattSession>,
}

enum PreparedListenerOtaV1TransferOwnership {
    Exclusive {
        transfer_guard: BleCaptureGuard,
        _ota_process_guard: BleOtaProcessGuard,
    },
    Staged,
}

pub(super) struct PreparedListenerOtaV1Transfer {
    target: OpenListenerOtaV1Target,
    snapshot: crate::embedded_ble::FirmwareOtaDeviceSnapshot,
    _preparation_guard: BleOtaPreparationGuard,
    ownership: PreparedListenerOtaV1TransferOwnership,
}

impl PreparedListenerOtaV1Transfer {
    pub(super) fn snapshot(&self) -> &crate::embedded_ble::FirmwareOtaDeviceSnapshot {
        &self.snapshot
    }

    pub(super) fn transfer(
        self,
        _firmware_sha256: &str,
        firmware_bytes: &[u8],
        manifest_chunk_bytes: usize,
        on_progress: Option<&dyn Fn(usize, usize)>,
    ) -> Result<crate::embedded_ble::FirmwareOtaTransferStats, String> {
        let Self {
            mut target,
            snapshot: _,
            _preparation_guard,
            ownership,
        } = self;
        let (transfer_guard, _ota_process_guard, prepared_under_exclusive_owner) = match ownership {
            PreparedListenerOtaV1TransferOwnership::Exclusive {
                transfer_guard,
                _ota_process_guard,
            } => (transfer_guard, _ota_process_guard, true),
            PreparedListenerOtaV1TransferOwnership::Staged => {
                let ota_process_guard = acquire_ble_ota_process_mutex("listener_ota_v1")?;
                let transfer_guard = BleCaptureGuard::enter(None)?;
                (transfer_guard, ota_process_guard, false)
            }
        };

        // Only a target opened while both transfer guards were already owned
        // can cross the ready/start signal without another GATT open. Legacy
        // staging opened before capture ownership: keep its secure reopen path.
        let mut pre_bulk_maintain_handoff = OtaPreBulkMaintainHandoff { session: None };
        let mut exclusive_prepared_target = if prepared_under_exclusive_owner {
            Some(target)
        } else {
            pre_bulk_maintain_handoff = OtaPreBulkMaintainHandoff::take_from(&mut target);
            drop(target);
            None
        };

        const SECURE_REOPEN_ROUNDS: usize = 3;
        let mut last_error: Option<String> = None;
        for round in 1..=SECURE_REOPEN_ROUNDS {
            let mut fresh = if let Some(prepared) = exclusive_prepared_target.take() {
                log::info!(
                    "[embedded-ble] Listener OTA v1: using target prepared under exclusive ownership round={round}/{SECURE_REOPEN_ROUNDS}"
                );
                prepared
            } else {
                // First round needs settle after capture-gate handoff; later rounds wait longer
                // for Windows to re-establish the encrypted GATT session.
                // TYPE:OTA is now sent while notify is still live; exclusive settle
                // only needs a short capture-gate quiet window (was 750/1200ms).
                // Round 1: short settle after exclusive handoff so encryption is up
                // before BEGIN. Prefer device 7.5 ms CI over WinRT 15 ms pin.
                let settle_ms = if round == 1 { 150 } else { 700 };
                std::thread::sleep(Duration::from_millis(settle_ms));
                match open_listener_ota_v1_target_after_active_link_handoff() {
                    Ok(fresh) => {
                        log::info!(
                            "[embedded-ble] Listener OTA v1: reopened secure OTA target after exclusive handoff before BEGIN round={round}/{SECURE_REOPEN_ROUNDS} (avoids protocol_error=14)"
                        );
                        pre_bulk_maintain_handoff.transfer_to_fresh_target(&fresh, round);
                        fresh
                    }
                    Err(err) => {
                        log::warn!(
                            "[embedded-ble] Listener OTA v1: secure reopen after exclusive handoff failed round={round}/{SECURE_REOPEN_ROUNDS}: {err}"
                        );
                        last_error = Some(err);
                        continue;
                    }
                }
            };
            // OTA owns only this exact target; do not alter unrelated BLE links.
            if let Err(err) = fresh.converge_active_link_before_begin(transfer_guard.session_id()) {
                log::warn!(
                    "[embedded-ble] Listener OTA v1: pre-BEGIN active-link convergence failed round={round}/{SECURE_REOPEN_ROUNDS}: {err}"
                );
                last_error = Some(err);
                drop(fresh);
                continue;
            }
            let reboot_disconnect_observer =
                OtaRebootDisconnectObserver::arm(&fresh, transfer_guard.session_id());
            match transfer_denzic_ota_v1_to_target(
                &fresh,
                transfer_guard.session_id(),
                firmware_bytes,
                manifest_chunk_bytes,
                on_progress,
            ) {
                Ok(stats) => {
                    let new_generation_boundary = reboot_disconnect_observer
                        .as_ref()
                        .map(|observer| {
                            observer.wait_for_new_generation(transfer_guard.session_id())
                        })
                        .unwrap_or(OtaRebootGenerationBoundary {
                            connected: false,
                            att_ready: false,
                        });
                    drop(reboot_disconnect_observer);
                    if new_generation_boundary.connected {
                        fresh.handoff_new_generation_to_post_confirm(transfer_guard.session_id());
                    }
                    if new_generation_boundary.att_ready {
                        log::info!(
                            "[embedded-ble] Denzic OTA v1 #{}: new-generation protocol target retained with ATT proof",
                            transfer_guard.session_id()
                        );
                    }
                    return Ok(stats);
                }
                Err(err) if is_retryable_listener_ota_v1_transfer_error(&err) => {
                    log::warn!(
                        "[embedded-ble] Listener OTA v1: transfer retryable error round={round}/{SECURE_REOPEN_ROUNDS}: {err}; will reopen secure target and retry"
                    );
                    last_error = Some(err);
                    // Drop fresh target before next reopen attempt.
                    drop(fresh);
                    continue;
                }
                Err(err) => {
                    // Non-retryable path — always keep the full host error in Type logs.
                    log::error!(
                        "[embedded-ble] Listener OTA v1: transfer failed round={round}/{SECURE_REOPEN_ROUNDS}: {err}"
                    );
                    return Err(err);
                }
            }
        }
        let final_error = last_error.unwrap_or_else(|| {
            "Listener OTA v1 failed: could not open a secure OTA GATT target after exclusive handoff"
                .to_string()
        });
        log::error!(
            "[embedded-ble] Listener OTA v1: secure reopen/transfer exhausted after {SECURE_REOPEN_ROUNDS} rounds: {final_error}"
        );
        Err(final_error)
    }
}

/// Host/link flakiness that should reopen the secure OTA target and retry transfer.
/// Owner 2026-07-28: mid-bulk SYNC failed with HRESULT 0x800704C7 (async cancel) and
/// was treated as hard fail after one round, freezing UI progress while device still
/// held ota_in_progress.
pub(super) fn is_retryable_listener_ota_v1_transfer_error(err: &str) -> bool {
    let lowered = err.to_ascii_lowercase();
    if is_listener_ota_v1_progress_stall_error(err)
        || err
            .strip_prefix("OTA sync failed: ")
            .unwrap_or(err)
            .starts_with("OTA device session ended:")
    {
        return false;
    }
    err.contains("protocol_error")
        || err.contains("ProtocolError")
        || err.contains("Insufficient")
        || lowered.contains("authentication")
        || lowered.contains("timed out")
        || lowered.contains("timeout")
        || lowered.contains("0x800704c7")
        || lowered.contains("async error")
        || lowered.contains("canceled")
        || lowered.contains("cancelled")
        || lowered.contains("gattcommunicationstatus")
}

pub(super) fn is_listener_ota_v1_progress_stall_error(err: &str) -> bool {
    err.to_ascii_lowercase()
        .contains("ota transfer progress stalled")
}

fn listener_ota_v1_retired_sync_session(
    confirmed_image_size: Option<u32>,
    fresh_bytes: &[u8],
) -> Option<denzic_ota_core::OtaStatus> {
    // A failed WinRT operation is not cancellation evidence. This helper is
    // called only with an uncached read from the exclusive transfer's target,
    // after this target acknowledged a receiving image through read_status.
    let image_size = confirmed_image_size.filter(|size| *size > 0)?;
    let status = denzic_ota_core::parse_status(fresh_bytes).ok()?;
    // A late SYNC reaches the core after its async reset and changes IDLE to
    // ERROR/BAD_STATE before this read. Both retain the reset's zero image,
    // byte and write counters; BAD_STATE on a still-owned image is different.
    let reset_state = (status.state == denzic_ota_core::STATE_IDLE
        && status.last_error == denzic_ota_core::ERROR_NONE)
        || (status.state == denzic_ota_core::STATE_ERROR
            && status.last_error == denzic_ota_core::ERROR_BAD_STATE);
    let reset_to_idle = reset_state
        && status.expected_size == 0
        && status.bytes_written == 0
        && status.data_write_count == 0;
    let image_failed = status.state == denzic_ota_core::STATE_ERROR
        && status.expected_size == image_size
        && status.bytes_written <= image_size
        && status.last_error != denzic_ota_core::ERROR_NONE;
    (reset_to_idle || image_failed).then_some(status)
}

struct ListenerOtaV1Transport<'a> {
    target: &'a OpenListenerOtaV1Target,
    transfer_id: u64,
    data_write_option: GattWriteOption,
    pending_wwr: Vec<IAsyncOperation<GattCommunicationStatus>>,
    pending_wwr_b: Vec<IAsyncOperation<GattCommunicationStatus>>,
    status_error_started: Option<std::time::Instant>,
    control_sequence: u32,
    confirmed_image_size: Option<u32>,
    sync_progress_pending: bool,
    encoded_raw_size: Option<u32>,
}

impl ListenerOtaV1Transport<'_> {
    fn probe_retired_sync_session(&self, remaining: Duration) -> Option<denzic_ota_core::OtaStatus> {
        self.confirmed_image_size?;
        let timeout = remaining.min(LISTENER_OTA_V1_STATUS_READ_TIMEOUT);
        if timeout.is_zero() {
            return None;
        }
        // Do not call read_status here: this is a one-shot observation inside
        // the original SYNC recovery deadline, not a second retry budget or
        // permission to reopen/restart a cancelled image. Failed/malformed
        // observations retain the existing transient-error recovery policy.
        let bytes = read_characteristic_bytes_with_timeout(
            &self.target.status,
            BluetoothCacheMode::Uncached,
            "Denzic OTA v1 sync recovery state",
            timeout,
        )
        .ok()?;
        listener_ota_v1_retired_sync_session(self.confirmed_image_size, &bytes)
    }

    fn cancel_pending_wwr(&mut self) {
        for pending in [&mut self.pending_wwr, &mut self.pending_wwr_b] {
            for operation in pending.drain(..) {
                let _ = operation.Cancel();
                let _ = operation.Close();
            }
        }
    }

    /// Complete all in-flight WWR ops on both lanes.
    fn flush_pending_wwr(&mut self) -> Result<(), String> {
        self.drain_pending_wwr_until(0, 0)
    }

    /// Poll both lanes together so dual-lane WWR completes in parallel.
    fn drain_pending_wwr_until(&mut self, max_a: usize, max_b: usize) -> Result<(), String> {
        let timeout = OTA_WRITE_TIMEOUT;
        if self.pending_wwr.len() <= max_a && self.pending_wwr_b.len() <= max_b {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + timeout;
        while self.pending_wwr.len() > max_a || self.pending_wwr_b.len() > max_b {
            let mut progressed = false;
            for (pending, label) in [
                (&mut self.pending_wwr, "Denzic OTA v1 data pipeline"),
                (&mut self.pending_wwr_b, "Denzic OTA v1 data_b pipeline"),
            ] {
                let mut index = 0usize;
                while index < pending.len() {
                    let operation = &pending[index];
                    match operation
                        .Status()
                        .map_err(|err| format!("BLE {label} write async status failed: {err}"))?
                    {
                        windows::Foundation::AsyncStatus::Completed => {
                            let operation = pending.remove(index);
                            let status = operation
                                .GetResults()
                                .map_err(|err| format!("BLE {label} write result failed: {err}"))?;
                            let _ = operation.Close();
                            if status != GattCommunicationStatus::Success {
                                return Err(format!(
                                    "BLE Denzic OTA v1 data pipeline write returned status={status:?}"
                                ));
                            }
                            progressed = true;
                        }
                        windows::Foundation::AsyncStatus::Error => {
                            let code = operation.ErrorCode().ok();
                            let _ = operation.Close();
                            pending.remove(index);
                            return Err(format!("BLE {label} write async error: {code:?}"));
                        }
                        windows::Foundation::AsyncStatus::Canceled => {
                            let _ = operation.Close();
                            pending.remove(index);
                            return Err(format!("BLE {label} write async canceled"));
                        }
                        windows::Foundation::AsyncStatus::Started => {
                            index += 1;
                        }
                        status => {
                            let _ = operation.Close();
                            pending.remove(index);
                            return Err(format!(
                                "BLE {label} write unknown async status={status:?}"
                            ));
                        }
                    }
                }
            }
            if self.pending_wwr.len() <= max_a && self.pending_wwr_b.len() <= max_b {
                break;
            }
            if std::time::Instant::now() >= deadline {
                self.cancel_pending_wwr();
                return Err(format!(
                    "OTA transfer progress stalled for {} ms while draining the BLE data pipeline",
                    timeout.as_millis()
                ));
            }
            if !progressed {
                std::thread::sleep(Duration::from_millis(
                    denzic_ble_windows::ASYNC_POLL_INTERVAL_MS,
                ));
            }
        }
        Ok(())
    }

    /// Enqueue one WWR on DATA (`lane_b=false`) or DATA_B (`lane_b=true`).
    /// Lane selection is owned by denzic_ota_core dual-lane alternation.
    fn enqueue_wwr_data_write(&mut self, packet: &[u8], lane_b: bool) -> Result<(), String> {
        let dual = self.target.data_b.is_some();
        let pipeline_depth = LISTENER_OTA_V1_WWR_PIPELINE_DEPTH;
        let depth_per_lane = if dual {
            (pipeline_depth + 1) / 2
        } else {
            pipeline_depth
        };

        if lane_b {
            let characteristic = self.target.data_b.as_ref().ok_or_else(|| {
                "Denzic OTA v1 data_b lane requested but characteristic missing".to_string()
            })?;
            let operation = start_gatt_write_with_option_async(
                characteristic,
                packet,
                GattWriteOption::WriteWithoutResponse,
                "Denzic OTA v1 data_b",
            )?;
            self.pending_wwr_b.push(operation);
        } else {
            let operation = start_gatt_write_with_option_async(
                &self.target.data,
                packet,
                GattWriteOption::WriteWithoutResponse,
                "Denzic OTA v1 data",
            )?;
            self.pending_wwr.push(operation);
        }

        let max_a = depth_per_lane.saturating_sub(1);
        let max_b = if dual {
            depth_per_lane.saturating_sub(1)
        } else {
            0
        };
        let total = self.pending_wwr.len() + self.pending_wwr_b.len();
        if self.pending_wwr.len() > max_a
            || self.pending_wwr_b.len() > max_b
            || total >= pipeline_depth
        {
            self.drain_pending_wwr_until(max_a, max_b)?;
        }
        Ok(())
    }
}

impl denzic_ota_core::OtaV1Transport for ListenerOtaV1Transport<'_> {
    fn write_control(
        &mut self,
        packet: &[u8; denzic_ota_core::CONTROL_BYTES],
    ) -> Result<(), String> {
        if packet[4] == denzic_ota_core::OP_ABORT {
            // A failed link may leave WWR operations permanently pending. ABORT
            // is best effort: cancel those handles and make one short write so
            // failure cleanup cannot hold the OTA gate for another minute.
            self.cancel_pending_wwr();
            return write_gatt_value_with_timeout(
                &self.target.control,
                packet,
                GattWriteOption::WriteWithResponse,
                OTA_ABORT_WRITE_TIMEOUT,
                "Denzic OTA v1 abort",
            )
            .map(|_| ());
        }
        let control_wire = listener_ota_v1_control_wire_packet(packet, self.encoded_raw_size)?;
        // Drain in-flight WWR before control so SYNC/status observe a settled
        // offset (skipping flush before SYNC caused HRESULT cancel mid-window).
        self.control_sequence = self.control_sequence.saturating_add(1);
        let control_sequence = self.control_sequence;
        let flush_pending_a = self.pending_wwr.len();
        let flush_pending_b = self.pending_wwr_b.len();
        let flush_started = std::time::Instant::now();
        self.flush_pending_wwr()?;
        let flush_elapsed = flush_started.elapsed();
        let is_sync = packet[4] == denzic_ota_core::OP_SYNC;
        let air_drain_hold = if is_sync && flush_pending_a + flush_pending_b > 0 {
            std::thread::sleep(LISTENER_OTA_V1_WWR_AIR_DRAIN_HOLD);
            LISTENER_OTA_V1_WWR_AIR_DRAIN_HOLD
        } else {
            Duration::ZERO
        };
        let label = match packet[4] {
            denzic_ota_core::OP_BEGIN => "Denzic OTA v1 begin",
            denzic_ota_core::OP_SYNC => "Denzic OTA v1 sync",
            denzic_ota_core::OP_ABORT => "Denzic OTA v1 abort",
            _ => "Denzic OTA v1 control",
        };
        // SYNC has no state transition on Firmware. Its following uncached status
        // read verifies the acknowledged offset, so avoid the slower detailed
        // WinRT write-result path while retaining ATT write-with-response.
        let use_status_write = listener_ota_v1_sync_control_uses_status_write(packet);
        // 设备 OTA control 特征值要求加密连接。BEGIN / SYNC / FINISH 等控制写在 GATT
        // session 还没完成加密/绑定、或长传输后加密丢失时都会 ATT protocol_error=14
        // (Insufficient Authentication)。短暂等待加密恢复后重试，避免第一次点 OTA 失败、
        // 或长传输结束 FINISH 失败（用户实测 FINISH 在 75s 传输后丢加密而失败）。
        // BEGIN 在 exclusive handoff 后尤其容易 14：多给几次 + 稍长间隔。
        // 2026-07-28 owner log: first-window SYNC hung for the old 8s write timeout
        // with no protocol_error. Device drains dual-lane flash queue under lock before
        // ATT-acking SYNC (ble_firmware_ota_drain_queued_data_locked) — large windows
        // can exceed 8s on ESP32 flash erase/write. Retry timeouts, not only ATT 14.
        let is_begin = packet[4] == denzic_ota_core::OP_BEGIN;
        const CONTROL_AUTH_RETRIES: usize = 5;
        let control_retry_delay_ms: u64 = if is_begin {
            1500
        } else if is_sync {
            300
        } else {
            1000
        };
        let mut attempt = 0usize;
        let mut sync_error_started: Option<std::time::Instant> = None;
        loop {
            // The first SYNC may legitimately wait while Firmware drains a 400
            // chunk flash queue. Only after WinRT reports a retryable BLE error
            // does the rolling 10-second recovery budget begin.
            let write_timeout = if let Some(started) = sync_error_started {
                let remaining = LISTENER_OTA_V1_PROGRESS_TIMEOUT.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(format!(
                        "OTA transfer progress stalled for {} ms after a BLE SYNC error",
                        LISTENER_OTA_V1_PROGRESS_TIMEOUT.as_millis()
                    ));
                }
                remaining
            } else if is_sync {
                OTA_SYNC_WRITE_TIMEOUT
            } else {
                OTA_WRITE_TIMEOUT
            };
            let result = if use_status_write {
                write_gatt_value_status_with_timeout(
                    &self.target.control,
                    &control_wire,
                    GattWriteOption::WriteWithResponse,
                    write_timeout,
                    label,
                )
            } else {
                write_gatt_value_with_timeout(
                    &self.target.control,
                    &control_wire,
                    GattWriteOption::WriteWithResponse,
                    write_timeout,
                    label,
                )
            };
            match result {
                Ok(_) => {
                    if is_sync {
                        self.sync_progress_pending = true;
                    }
                    log::info!(
                        "[embedded-ble] Denzic OTA v1 #{}: control boundary seq={} op={} pending_a={} pending_b={} flush_ms={} air_drain_ms={} control_after_flush_ms={}",
                        self.transfer_id,
                        control_sequence,
                        packet[4],
                        flush_pending_a,
                        flush_pending_b,
                        flush_elapsed.as_millis(),
                        air_drain_hold.as_millis(),
                        flush_started.elapsed().saturating_sub(flush_elapsed).as_millis()
                    );
                    return Ok(());
                }
                Err(err) => {
                    let lowered = err.to_ascii_lowercase();
                    let is_auth = err.contains("protocol_error")
                        || err.contains("ProtocolError")
                        || lowered.contains("authentication")
                        || lowered.contains("insufficient");
                    let is_timeout = lowered.contains("timed out") || lowered.contains("timeout");
                    let is_cancel = lowered.contains("0x800704c7")
                        || lowered.contains("async error")
                        || lowered.contains("canceled")
                        || lowered.contains("cancelled");
                    let retryable = is_auth || is_timeout || is_cancel;
                    if is_sync && retryable {
                        let started =
                            *sync_error_started.get_or_insert_with(std::time::Instant::now);
                        let remaining =
                            LISTENER_OTA_V1_PROGRESS_TIMEOUT.saturating_sub(started.elapsed());
                        if let Some(status) = self.probe_retired_sync_session(remaining) {
                            log::warn!(
                                "[embedded-ble] Denzic OTA v1 #{}: fresh device status ended current image; state={} error={} bytes={}/{} recovery_ms={}",
                                self.transfer_id,
                                status.state,
                                status.last_error,
                                status.bytes_written,
                                status.expected_size,
                                started.elapsed().as_millis()
                            );
                            return Err(format!(
                                "OTA device session ended: fresh state={} error={} bytes={}/{} after confirmed image={}; SYNC transport error: {err}",
                                status.state,
                                status.last_error,
                                status.bytes_written,
                                status.expected_size,
                                self.confirmed_image_size.unwrap_or_default()
                            ));
                        }
                        let elapsed = started.elapsed();
                        if elapsed >= LISTENER_OTA_V1_PROGRESS_TIMEOUT {
                            return Err(format!(
                                "OTA transfer progress stalled for {} ms after a BLE SYNC error: {err}",
                                LISTENER_OTA_V1_PROGRESS_TIMEOUT.as_millis()
                            ));
                        }
                        let kind = if is_timeout {
                            "timeout"
                        } else if is_cancel {
                            "cancel/async"
                        } else {
                            "auth/encryption"
                        };
                        log::warn!(
                            "[embedded-ble] Denzic OTA v1 #{}: {} failed ({}); retrying within {}ms recovery budget attempt={}",
                            self.transfer_id,
                            label,
                            kind,
                            LISTENER_OTA_V1_PROGRESS_TIMEOUT.as_millis(),
                            attempt + 1
                        );
                        let remaining =
                            LISTENER_OTA_V1_PROGRESS_TIMEOUT.saturating_sub(started.elapsed());
                        std::thread::sleep(
                            Duration::from_millis(control_retry_delay_ms).min(remaining),
                        );
                        attempt = attempt.saturating_add(1);
                        continue;
                    }
                    let needs_retry = attempt < CONTROL_AUTH_RETRIES && retryable;
                    if needs_retry {
                        let kind = if is_timeout {
                            "timeout"
                        } else if is_cancel {
                            "cancel/async"
                        } else {
                            "auth/encryption"
                        };
                        log::warn!(
                            "[embedded-ble] Denzic OTA v1 #{}: {} failed ({}); waiting {}ms then retry attempt={}/{}",
                            self.transfer_id,
                            label,
                            kind,
                            control_retry_delay_ms,
                            attempt + 1,
                            CONTROL_AUTH_RETRIES
                        );
                        let _ = self.flush_pending_wwr();
                        std::thread::sleep(Duration::from_millis(control_retry_delay_ms));
                        attempt = attempt.saturating_add(1);
                        continue;
                    }
                    return Err(err);
                }
            }
        }
    }

    fn dual_lane_available(&self) -> bool {
        self.target.data_b.is_some()
    }

    fn write_data_b(&mut self, packet: &[u8]) -> Result<(), String> {
        if self.data_write_option == GattWriteOption::WriteWithoutResponse {
            match self.enqueue_wwr_data_write(packet, true) {
                Ok(()) => return Ok(()),
                Err(primary_err) => {
                    if is_listener_ota_v1_progress_stall_error(&primary_err) {
                        return Err(primary_err);
                    }
                    log::warn!(
                        "[embedded-ble] Denzic OTA v1 data_b WWR pipeline failed: {primary_err}; falling back to blocking write"
                    );
                    let _ = self.flush_pending_wwr();
                }
            }
        } else {
            self.flush_pending_wwr()?;
        }
        let characteristic = self
            .target
            .data_b
            .as_ref()
            .ok_or_else(|| "Denzic OTA v1 data_b characteristic missing".to_string())?;
        write_gatt_value_with_timeout(
            characteristic,
            packet,
            GattWriteOption::WriteWithoutResponse,
            OTA_WRITE_TIMEOUT,
            "Denzic OTA v1 data_b",
        )
        .map(|_| ())
    }

    fn write_data(&mut self, packet: &[u8]) -> Result<(), String> {
        if self.data_write_option == GattWriteOption::WriteWithoutResponse {
            match self.enqueue_wwr_data_write(packet, false) {
                Ok(()) => return Ok(()),
                Err(primary_err) => {
                    if is_listener_ota_v1_progress_stall_error(&primary_err) {
                        return Err(primary_err);
                    }
                    log::warn!(
                        "[embedded-ble] Denzic OTA v1 data WWR pipeline failed: {primary_err}; falling back to blocking write"
                    );
                    let _ = self.flush_pending_wwr();
                    // fall through to blocking path / option fallback
                }
            }
        } else {
            self.flush_pending_wwr()?;
        }
        let result = write_listener_ota_v1_value_with_fallback(
            &self.target.data,
            packet,
            self.data_write_option,
            OTA_WRITE_TIMEOUT,
            "Denzic OTA v1 data",
        );
        self.data_write_option = result?;
        Ok(())
    }

    fn read_status(&mut self) -> Result<Vec<u8>, String> {
        let timeout = self
            .status_error_started
            .map(|started| {
                LISTENER_OTA_V1_PROGRESS_TIMEOUT
                    .saturating_sub(started.elapsed())
                    .min(LISTENER_OTA_V1_STATUS_READ_TIMEOUT)
            })
            .unwrap_or(LISTENER_OTA_V1_STATUS_READ_TIMEOUT);
        if timeout.is_zero() {
            return Err(format!(
                "OTA transfer progress stalled for {} ms after a BLE status error",
                LISTENER_OTA_V1_PROGRESS_TIMEOUT.as_millis()
            ));
        }
        let result = self.flush_pending_wwr().and_then(|_| {
            read_characteristic_bytes_with_timeout(
                &self.target.status,
                BluetoothCacheMode::Uncached,
                "Denzic OTA v1 status",
                timeout,
            )
        });
        match result {
            Ok(bytes) => {
                self.status_error_started = None;
                if let Ok(status) = denzic_ota_core::parse_status(&bytes) {
                    if status.state == denzic_ota_core::STATE_RECEIVING
                        && status.expected_size > 0
                        && status.bytes_written <= status.expected_size
                        && matches!(
                            status.last_error,
                            denzic_ota_core::ERROR_NONE | denzic_ota_core::ERROR_OFFSET_MISMATCH
                        )
                    {
                        self.confirmed_image_size = Some(status.expected_size);
                    }
                    if listener_ota_v1_sync_progress_confirms_prime(
                        self.sync_progress_pending, status.state, status.last_error,
                        status.bytes_written, status.expected_size,
                    ) {
                        if let Some(prime) = self.target.throughput_request.as_ref() {
                            prime.close("first_device_confirmed_sync_progress");
                        }
                        self.sync_progress_pending = false;
                    }
                }
                Ok(bytes)
            }
            Err(error) => {
                let started = *self
                    .status_error_started
                    .get_or_insert_with(std::time::Instant::now);
                if started.elapsed() >= LISTENER_OTA_V1_PROGRESS_TIMEOUT {
                    Err(format!(
                        "OTA transfer progress stalled for {} ms after a BLE status error: {error}",
                        LISTENER_OTA_V1_PROGRESS_TIMEOUT.as_millis()
                    ))
                } else {
                    Err(error)
                }
            }
        }
    }

    fn status_retry_wait(&mut self, attempt: u8) {
        log::warn!(
            "[embedded-ble] Denzic OTA v1 #{}: retrying transient status read (attempt={})",
            self.transfer_id,
            attempt + 1
        );
        std::thread::sleep(LISTENER_OTA_V1_STATUS_POLL_INTERVAL);
    }

    fn write_finish(
        &mut self,
        packet: &[u8; denzic_ota_core::CONTROL_BYTES],
    ) -> Result<(), String> {
        self.flush_pending_wwr()?;
        // FINISH 和 BEGIN 一样要求加密 GATT session。长传输(~75s)后 session 加密可能
        // 丢失，FINISH 会 ATT protocol_error=14 (Insufficient Authentication)。等待加密
        // 恢复后重试，避免长传输结束却提交失败。reboot handoff 错误（设备已重启）不算。
        const FINISH_AUTH_RETRIES: usize = 5;
        const FINISH_AUTH_RETRY_DELAY_MS: u64 = 1000;
        for attempt in 0..(FINISH_AUTH_RETRIES + 1) {
            match write_gatt_value_with_timeout(
                &self.target.control,
                packet,
                GattWriteOption::WriteWithResponse,
                OTA_FINISH_WRITE_TIMEOUT,
                "Denzic OTA v1 finish",
            ) {
                Ok(_) => return Ok(()),
                Err(error) if is_ota_finish_reboot_handoff_error(&error) => {
                    log::info!(
                        "[embedded-ble] Denzic OTA v1 #{}: finish completed through reboot handoff: {}",
                        self.transfer_id,
                        error
                    );
                    return Ok(());
                }
                Err(error) => {
                    let needs_auth_retry = attempt < FINISH_AUTH_RETRIES
                        && (error.contains("protocol_error") || error.contains("ProtocolError"));
                    if needs_auth_retry {
                        log::warn!(
                            "[embedded-ble] Denzic OTA v1 #{}: finish write {} — GATT session 加密/绑定未就绪，等待 {}ms 后重试 attempt={}",
                            self.transfer_id,
                            error,
                            FINISH_AUTH_RETRY_DELAY_MS,
                            attempt + 1
                        );
                        std::thread::sleep(std::time::Duration::from_millis(
                            FINISH_AUTH_RETRY_DELAY_MS,
                        ));
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        unreachable!("write_finish retry loop must return inside the loop")
    }
}

include!("ota_wire.rs");
include!("ota_transfer.rs");

fn read_dis_metadata_from_discovered_services(
    bluetooth_address: Option<u64>,
) -> (Option<String>, Option<String>, Option<String>, Option<u8>) {
    // One exact-peer DIS service and one complete characteristic collection.
    // Reopening/filtering the same service per UUID produced a model-only
    // snapshot even when the on-air collection already contained 0x2A27.
    let identity =
        with_optional_discovered_service(DIS_SERVICE_UUID, bluetooth_address, |service| {
            let timeout = BLE_DISCOVERY_TIMEOUT.min(Duration::from_secs(2));
            let result = service
                .GetCharacteristicsWithCacheModeAsync(BluetoothCacheMode::Uncached)
                .ok()?
                .wait_ble_result(timeout, "DIS identity characteristic collection")
                .ok()?;
            if result.Status().ok()? != GattCommunicationStatus::Success {
                return None;
            }
            let characteristics = result.Characteristics().ok()?;
            let read_string = |uuid: GUID| -> Option<String> {
                for index in 0..characteristics.Size().ok()? {
                    let characteristic = characteristics.GetAt(index).ok()?;
                    if characteristic.Uuid().ok()? != uuid {
                        continue;
                    }
                    let bytes = read_characteristic_bytes_with_timeout(
                        &characteristic,
                        BluetoothCacheMode::Uncached,
                        "DIS identity metadata",
                        timeout,
                    )
                    .ok()?;
                    return String::from_utf8(bytes)
                        .ok()
                        .map(|value| value.trim_matches(char::from(0)).trim().to_string())
                        .filter(|value| !value.is_empty());
                }
                None
            };
            Some((
                read_string(DIS_MODEL_NUMBER_UUID),
                read_string(DIS_HARDWARE_REVISION_UUID),
                read_string(DIS_FIRMWARE_REVISION_UUID),
            ))
        })
        .unwrap_or_default();
    let battery = read_optional_u8_characteristic_from_discovered_service(
        BATTERY_SERVICE_UUID,
        BATTERY_LEVEL_UUID,
        bluetooth_address,
    );
    (identity.0, identity.1, identity.2, battery)
}

fn remaining_ble_timeout(
    deadline: Instant,
    cap: Duration,
    label: &str,
) -> Result<Duration, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(format!("BLE {label} timed out before operation started"));
    }
    Ok(remaining.min(cap).max(Duration::from_millis(1)))
}

include!("notify_open.rs");
include!("settings_target.rs");

fn ensure_paired_listener_for_advertisement_gatt(
    context: &str,
    addresses: &[u64],
    allow_pnp_service_signature_cache: bool,
) -> Result<(), String> {
    if addresses.is_empty() {
        return Err(format!(
            "{context} advertisement scan returned no Listener addresses before GATT fallback"
        ));
    }

    if paired_listener_device_visible_for_addresses(
        context,
        addresses,
        allow_pnp_service_signature_cache,
    )? {
        return Ok(());
    }

    let address_list = addresses
        .iter()
        .map(|address| format!("{address:012X}"))
        .collect::<Vec<_>>()
        .join(",");
    Err(format!(
        "No paired BLE device found in Windows Bluetooth pairing store for advertised Listener address(es) {address_list}; skipping {context} advertisement GATT fallback until Windows pairing completes"
    ))
}

fn paired_listener_device_visible_for_addresses(
    context: &str,
    addresses: &[u64],
    allow_pnp_service_signature_cache: bool,
) -> Result<bool, String> {
    let target_name = effective_bluetooth_target_name(None);
    let target_addresses = listener_recovery_target_addresses();
    let selector = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true).map_err(|err| {
        format!("paired BLE device selector failed before advertisement GATT fallback: {err}")
    })?;
    let devices = DeviceInformation::FindAllAsyncAqsFilter(&selector)
        .map_err(|err| {
            format!("paired BLE device query failed before advertisement GATT fallback: {err}")
        })
        .and_then(|op| {
            wait_async_operation(
                op,
                BLE_DISCOVERY_TIMEOUT,
                "paired BLE device query before advertisement GATT fallback",
            )
        })?;
    let count = devices.Size().map_err(|err| {
        format!(
            "paired BLE device collection size failed before advertisement GATT fallback: {err}"
        )
    })?;

    for index in 0..count {
        let info = devices.GetAt(index).map_err(|err| {
            format!(
                "paired BLE device entry {index} read failed before advertisement GATT fallback: {err}"
            )
        })?;
        let name = info
            .Name()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        let id = info
            .Id()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        let address = parse_bluetooth_address_from_device_id(&id);
        let address_matches = address
            .is_some_and(|value| addresses.contains(&value) || target_addresses.contains(&value));
        let name_matches = bluetooth_name_matches_expected(&name, &target_name);
        if !address_matches && !name_matches {
            continue;
        }
        let paired = info
            .Pairing()
            .and_then(|pairing| pairing.IsPaired())
            .unwrap_or(false);
        if paired {
            log::info!(
                "[embedded-ble] {context}: paired Windows BLE device visible name={name:?} address={:?}; allowing advertised GATT fallback while service index refreshes",
                address.map(crate::embedded_ble::format_bluetooth_address)
            );
            return Ok(true);
        }
    }

    if allow_pnp_service_signature_cache {
        match listener_pnp_service_signature_addresses() {
            Ok(pnp_addresses)
                if pnp_addresses
                    .iter()
                    .any(|address| addresses.contains(address)) =>
            {
                let labels = pnp_addresses
                    .iter()
                    .map(|address| format!("{address:012X}"))
                    .collect::<Vec<_>>();
                log::info!(
                    "[embedded-ble] {context}: Windows PnP Listener service node visible for advertised address(es) {labels:?}; allowing advertised GATT fallback while AEP pairing cache refreshes"
                );
                return Ok(true);
            }
            Ok(_) => {}
            Err(err) => {
                log::warn!(
                    "[embedded-ble] {context}: Windows PnP Listener service-signature pairing check failed before advertisement GATT fallback: {err}"
                );
            }
        }
    }

    Ok(false)
}

// Maps a platform GATT cache policy (denzic_ble_pairing, protocol section 9)
// onto the WinRT cache-mode attempt sequence. The platform table decides
// which policy each scenario uses; this adapter only translates the modes.
fn bluetooth_cache_modes_for_policy(
    policy: denzic_ble_pairing::GattCachePolicy,
) -> &'static [BluetoothCacheMode] {
    match policy {
        denzic_ble_pairing::GattCachePolicy::CachedOnly => &[BluetoothCacheMode::Cached],
        denzic_ble_pairing::GattCachePolicy::UncachedOnly => &[BluetoothCacheMode::Uncached],
        denzic_ble_pairing::GattCachePolicy::UncachedFirst => {
            &[BluetoothCacheMode::Uncached, BluetoothCacheMode::Cached]
        }
        denzic_ble_pairing::GattCachePolicy::CachedFirst => {
            &[BluetoothCacheMode::Cached, BluetoothCacheMode::Uncached]
        }
    }
}

fn open_notify_target_for_known_addresses(
    context: &str,
    preferred_address: Option<u64>,
) -> Result<OpenNotifyTarget, String> {
    open_notify_target_for_known_addresses_with_cache_modes(
        context,
        preferred_address,
        bluetooth_cache_modes_for_policy(denzic_ble_pairing::KNOWN_ADDRESS_NOTIFY_CACHE_POLICY),
        true,
    )
}

fn open_notify_target_for_known_addresses_with_cache_modes(
    context: &str,
    preferred_address: Option<u64>,
    cache_modes: &[BluetoothCacheMode],
    include_recovery_addresses: bool,
) -> Result<OpenNotifyTarget, String> {
    let mut addresses = Vec::new();
    if let Some(address) = preferred_address {
        push_unique_address(&mut addresses, address);
    }
    if include_recovery_addresses {
        for address in listener_recovery_target_addresses() {
            push_unique_address(&mut addresses, address);
        }
    }
    if let Some(address) = configured_bluetooth_address() {
        push_unique_address(&mut addresses, address);
    }
    if addresses.is_empty() {
        return Err(format!("{context}: no known Listener BLE address"));
    }

    let mut last_error = None;
    for address in addresses {
        match open_notify_target_for_device_with_cache_modes(address, cache_modes) {
            Ok(target) => {
                remember_runtime_bluetooth_target_address_for_current(
                    address,
                    "known address audio notify",
                );
                log::info!(
                    "[embedded-ble] {context}: selected known Listener address={address:012X}"
                );
                return Ok(target);
            }
            Err(err) => {
                last_error = Some(format!(
                    "{context}: known Listener address {address:012X} failed: {err}"
                ));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| format!("{context}: no usable known Listener address")))
}

fn recovery_swift_pair_advertisement_visible_for_persisted_address(address: u64) -> bool {
    let target_name = effective_bluetooth_target_name(None);
    match listener_swift_pair_advertisement_visible_for_address(
        "persisted audio notify recovery guard",
        &target_name,
        address,
        TYPE_READY_RECOVERY_PAIRING_ADV_PROBE_TIMEOUT,
    ) {
        Ok(visible) => visible,
        Err(err) => {
            log::info!(
                "[embedded-ble] persisted audio notify recovery guard scan skipped target={target_name:?} address={address:012X}: {err}"
            );
            false
        }
    }
}

fn active_capture_disconnect_recovery_pairing_error(reason: &str) -> Option<String> {
    let address = persisted_successful_notify_target_address_for_current()?;
    let recovery_advertisement_visible =
        recovery_swift_pair_advertisement_visible_for_persisted_address(address);
    let action = denzic_ble_pairing::decide_host_recovery(denzic_ble_pairing::HostRecoveryInput {
        link_ready: false,
        pairing_present: false,
        recovery_advertisement_visible,
        retry_budget_remaining: true,
    });
    if action != denzic_ble_pairing::HostRecoveryAction::RequestAutomaticPair {
        return None;
    }
    Some(format!(
        "Listener recovery Swift Pair advertisement visible for active capture address {address:012X} after {reason}; missing pairing must use Type automatic PairAsync recovery before declaring notify ready"
    ))
}

fn open_notify_target_from_advertisement() -> Result<OpenNotifyTarget, String> {
    let addresses = audio_target_advertisement_addresses("audio notify")?;
    ensure_paired_listener_for_advertisement_gatt("audio notify", &addresses, false)?;
    let mut last_error = None;
    for address in addresses {
        match open_notify_target_for_device(address) {
            Ok(target) => {
                remember_runtime_bluetooth_target_address_for_current(
                    address,
                    "advertised audio notify",
                );
                log::info!(
                    "[embedded-ble] selected audio notify advertisement address={address:012X}"
                );
                return Ok(target);
            }
            Err(err) => {
                last_error = Some(format!(
                    "advertised audio notify address {address:012X} failed: {err}"
                ));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        "audio notify advertisement scan returned no usable addresses".to_string()
    }))
}

fn open_notify_target_from_recent_pairing_advertisement(
    state: &RecentPairingFastGattState,
) -> Result<OpenNotifyTarget, String> {
    let mut addresses = Vec::new();
    if let Some(address) = state.address {
        push_unique_address(&mut addresses, address);
    }
    match scan_ble_advertisements_by_name(
        "recent pairing audio notify",
        &state.target_name,
        AUDIO_ADVERTISEMENT_SCAN_TIMEOUT,
    ) {
        Ok(scanned_addresses) => {
            for address in scanned_addresses {
                push_unique_address(&mut addresses, address);
            }
        }
        Err(err) => {
            log::info!(
                "[embedded-ble] recent pairing audio notify advertisement refresh target={:?} failed: {}",
                state.target_name,
                err.chars().take(240).collect::<String>()
            );
        }
    }
    if addresses.is_empty() {
        return Err(format!(
            "recent pairing audio notify has no fresh address target={:?}",
            state.target_name
        ));
    }
    ensure_paired_listener_for_advertisement_gatt("recent pairing audio notify", &addresses, true)?;
    let mut last_error = None;
    for address in addresses {
        match open_notify_target_for_device(address) {
            Ok(target) => {
                remember_runtime_bluetooth_target_address_for_current(
                    address,
                    "recent pairing advertised audio notify",
                );
                log::info!(
                    "[embedded-ble] selected recent-pairing advertised audio notify address={address:012X} target={:?}",
                    state.target_name
                );
                return Ok(target);
            }
            Err(err) => {
                last_error = Some(format!(
                    "recent pairing advertised audio notify address {address:012X} failed: {err}"
                ));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        "recent pairing audio notify advertisement scan returned no usable addresses".to_string()
    }))
}

fn open_audio_control_target_from_advertisement() -> Result<OpenAudioControlTarget, String> {
    let addresses = audio_target_advertisement_addresses("audio control")?;
    // After re-pair / full flash, AEP pairing store can lag while PnP already
    // shows HID/Listener nodes for the advertised address. Allow PnP signature
    // so TYPE:OTA handoff (and other control) can open GATT during that window
    // instead of failing OTA prepare with "no paired BLE device".
    ensure_paired_listener_for_advertisement_gatt("audio control", &addresses, true)?;
    let mut last_error = None;
    for address in addresses {
        match open_audio_control_target_for_device(address) {
            Ok(target) => {
                remember_runtime_bluetooth_target_address_for_current(
                    address,
                    "advertised audio control",
                );
                log::info!(
                    "[embedded-ble] selected audio control advertisement address={address:012X}"
                );
                return Ok(target);
            }
            Err(err) => {
                last_error = Some(format!(
                    "advertised audio control address {address:012X} failed: {err}"
                ));
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        "audio control advertisement scan returned no usable addresses".to_string()
    }))
}

fn audio_target_advertisement_addresses(kind: &str) -> Result<Vec<u64>, String> {
    if let Some(address) = configured_bluetooth_address_from_env() {
        log::info!(
            "[embedded-ble] using pinned env-configured {kind} BLE address {}",
            crate::embedded_ble::format_bluetooth_address(address)
        );
        return Ok(vec![address]);
    }

    let mut addresses = Vec::new();
    let scan_result = if let Some(expected_name) = configured_bluetooth_target_name() {
        scan_ble_advertisements_by_name(kind, &expected_name, AUDIO_ADVERTISEMENT_SCAN_TIMEOUT)
    } else {
        scan_listener_audio_advertisements(kind, AUDIO_ADVERTISEMENT_SCAN_TIMEOUT)
    };
    let mut errors = Vec::new();
    match scan_result {
        Ok(scanned_addresses) => {
            for address in scanned_addresses {
                push_unique_address(&mut addresses, address);
            }
        }
        Err(err) => errors.push(err),
    }

    match listener_pnp_service_signature_addresses() {
        Ok(pnp_addresses) => {
            for address in pnp_addresses {
                push_unique_address(&mut addresses, address);
            }
        }
        Err(err) => {
            log::warn!(
                "[embedded-ble] {kind}: Windows PnP address refresh failed during advertisement fallback: {err}"
            );
        }
    }

    if let Some(address) = runtime_bluetooth_target_address() {
        let was_empty = addresses.is_empty();
        push_unique_address(&mut addresses, address);
        log::info!(
            "[embedded-ble] appended cached runtime {kind} BLE address {} after fresh Windows candidates",
            crate::embedded_ble::format_bluetooth_address(address)
        );
        if was_empty {
            log::warn!(
                "[embedded-ble] using cached runtime {kind} BLE address only because fresh advertisement/PnP discovery returned no address"
            );
        }
    }

    if addresses.is_empty() {
        return Err(errors
            .pop()
            .unwrap_or_else(|| format!("{kind} address discovery returned no usable address")));
    }
    Ok(addresses)
}

pub(super) fn remember_current_bluetooth_target_address_for_name(
    next_target_name: &str,
    timeout: Duration,
    context: &str,
) -> Option<u64> {
    let address = find_current_bluetooth_target_address_for_name(next_target_name, timeout, context);
    remember_owned_bluetooth_rename_handoff(address, next_target_name);
    address
}

fn remember_owned_bluetooth_rename_handoff(address: Option<u64>, next_target_name: &str) {
    let state = address.filter(|address| *address != 0).and_then(|address| {
        normalize_bluetooth_target_name(next_target_name).map(|target_name| {
            RuntimeBluetoothTargetAddress {
                address, target_name, learned_at: Instant::now(),
                valid_for: BLE_RENAME_ADDRESS_GRACE_WINDOW,
            }
        })
    });
    if let Ok(mut slot) = OWNED_BLUETOOTH_RENAME_HANDOFF.get_or_init(|| Mutex::new(None)).lock() {
        *slot = state;
    }
}

fn find_current_bluetooth_target_address_for_name(
    next_target_name: &str,
    timeout: Duration,
    context: &str,
) -> Option<u64> {
    let next_target_name = normalize_bluetooth_target_name(next_target_name)?;
    if let Some(address) = configured_bluetooth_address_from_env() {
        remember_runtime_bluetooth_target_address_for_name(
            address,
            &next_target_name,
            BLE_RENAME_ADDRESS_GRACE_WINDOW,
            context,
        );
        return Some(address);
    }

    if let Some(address) =
        recent_listener_pairing_fast_gatt_address().or_else(runtime_bluetooth_target_address)
    {
        log::info!(
            "[embedded-ble] {context}: retaining authoritative current/recent-pair address {} across target transition next={next_target_name:?}",
            crate::embedded_ble::format_bluetooth_address(address)
        );
        remember_runtime_bluetooth_target_address_for_name(
            address,
            &next_target_name,
            BLE_RENAME_ADDRESS_GRACE_WINDOW,
            context,
        );
        return Some(address);
    }

    let current_target_name = effective_bluetooth_target_name(None);
    let discovery_timeout = timeout.clamp(Duration::from_millis(300), Duration::from_secs(2));
    let address = find_bluetooth_target_service_address(
        SERVICE_UUID,
        &current_target_name,
        discovery_timeout,
        context,
    )
    .or_else(|| {
        find_bluetooth_target_service_address(
            OTA_SERVICE_UUID,
            &current_target_name,
            discovery_timeout,
            context,
        )
    })
    .or_else(|| {
        find_paired_bluetooth_target_address(&current_target_name, discovery_timeout, context)
    })
    .or_else(|| {
        scan_ble_advertisements_by_name(context, &current_target_name, discovery_timeout)
            .ok()
            .and_then(|addresses| addresses.into_iter().next())
    });

    if let Some(address) = address {
        remember_runtime_bluetooth_target_address_for_name(
            address,
            &next_target_name,
            BLE_RENAME_ADDRESS_GRACE_WINDOW,
            context,
        );
    } else {
        log::info!(
            "[embedded-ble] {context}: no current Listener address learned before target transition current={current_target_name:?} next={next_target_name:?}"
        );
    }
    address
}

pub(super) fn wait_for_bluetooth_target_advertisement_by_name(
    target_name: &str,
    timeout: Duration,
    context: &str,
) -> Result<u64, String> {
    let target_name = normalize_bluetooth_target_name(target_name)
        .ok_or_else(|| format!("{context}: empty BLE target name"))?;
    if let Some(address) = configured_bluetooth_address_from_env() {
        remember_runtime_bluetooth_target_address_for_name(
            address,
            &target_name,
            BLE_RENAME_ADDRESS_GRACE_WINDOW,
            context,
        );
        return Ok(address);
    }
    let advertisements = scan_listener_advertisements(context, Some(&target_name), timeout)?;
    let (address, address_type, _) = advertisements
        .into_iter()
        .next()
        .ok_or_else(|| format!("{context}: advertisement scan returned no address"))?;
    remember_recovery_pairing_address_type(address, address_type, context);
    remember_runtime_bluetooth_target_address_for_name(
        address,
        &target_name,
        BLE_RENAME_ADDRESS_GRACE_WINDOW,
        context,
    );
    Ok(address)
}

fn find_bluetooth_target_service_address(
    service_uuid: GUID,
    target_name: &str,
    timeout: Duration,
    context: &str,
) -> Option<u64> {
    denzic_ble_windows::find_bluetooth_target_service_address(
        service_uuid,
        target_name,
        timeout,
        context,
        &ble_wait_cancel(),
    )
}

fn find_paired_bluetooth_target_address(
    target_name: &str,
    timeout: Duration,
    context: &str,
) -> Option<u64> {
    denzic_ble_windows::find_paired_bluetooth_target_address(
        target_name,
        timeout,
        context,
        &ble_wait_cancel(),
    )
}

fn read_optional_string_characteristic(
    device: &BluetoothLEDevice,
    service_uuid: GUID,
    characteristic_uuid: GUID,
) -> Option<String> {
    denzic_ble_windows::read_optional_string_characteristic(
        device,
        service_uuid,
        characteristic_uuid,
        &ble_wait_cancel(),
    )
}

fn read_optional_string_characteristic_from_service_with_timeout(
    service: &GattDeviceService,
    characteristic_uuid: GUID,
    cache_mode: BluetoothCacheMode,
    timeout: Duration,
) -> Option<String> {
    denzic_ble_windows::read_optional_string_characteristic_from_service_with_timeout(
        service,
        characteristic_uuid,
        cache_mode,
        timeout,
        &ble_wait_cancel(),
    )
}

fn read_optional_string_characteristic_from_service(
    service: &GattDeviceService,
    characteristic_uuid: GUID,
    cache_mode: BluetoothCacheMode,
) -> Option<String> {
    denzic_ble_windows::read_optional_string_characteristic_from_service(
        service,
        characteristic_uuid,
        cache_mode,
        &ble_wait_cancel(),
    )
}

fn readiness_field(readiness: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    readiness
        .split(';')
        .find_map(|token| token.strip_prefix(&prefix))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn readiness_hardware_revision(readiness: &str) -> Option<String> {
    for key in ["hardware_revision", "board", "model"] {
        if let Some(value) = readiness_field(readiness, key) {
            return Some(normalize_listener_hardware_revision(&value).unwrap_or(value));
        }
    }
    None
}

use super::ota_hardware_identity::{
    normalize_listener_hardware_revision, normalize_listener_ota_hardware_revision,
};

fn readiness_bool(readiness: &str, key: &str) -> Option<bool> {
    readiness_field(readiness, key).and_then(|value| match value.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    })
}

fn readiness_u8(readiness: &str, key: &str) -> Option<u8> {
    readiness_field(readiness, key)
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|value| *value <= 100)
}

fn split_capability_tokens(capabilities: &str) -> Vec<String> {
    capabilities
        .split(';')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn read_optional_u8_characteristic(
    device: &BluetoothLEDevice,
    service_uuid: GUID,
    characteristic_uuid: GUID,
) -> Option<u8> {
    denzic_ble_windows::read_optional_u8_characteristic(
        device,
        service_uuid,
        characteristic_uuid,
        &ble_wait_cancel(),
    )
}

fn read_optional_string_characteristic_from_discovered_service(
    service_uuid: GUID,
    characteristic_uuid: GUID,
    bluetooth_address: Option<u64>,
) -> Option<String> {
    read_optional_characteristic_bytes_from_discovered_service(
        service_uuid,
        characteristic_uuid,
        bluetooth_address,
    )
    .and_then(|bytes| String::from_utf8(bytes).ok())
    .map(|value| value.trim_matches(char::from(0)).trim().to_string())
    .filter(|value| !value.is_empty())
}

fn read_optional_u8_characteristic_from_discovered_service(
    service_uuid: GUID,
    characteristic_uuid: GUID,
    bluetooth_address: Option<u64>,
) -> Option<u8> {
    read_optional_characteristic_bytes_from_discovered_service(
        service_uuid,
        characteristic_uuid,
        bluetooth_address,
    )
    .and_then(|bytes| bytes.first().copied())
}

fn read_optional_characteristic_bytes_from_discovered_service(
    service_uuid: GUID,
    characteristic_uuid: GUID,
    bluetooth_address: Option<u64>,
) -> Option<Vec<u8>> {
    with_optional_discovered_service(service_uuid, bluetooth_address, |service| {
        read_optional_characteristic_from_service(
            service,
            characteristic_uuid,
            BluetoothCacheMode::Uncached,
        )
    })
}

fn with_optional_discovered_service<T>(
    service_uuid: GUID,
    bluetooth_address: Option<u64>,
    mut read: impl FnMut(&GattDeviceService) -> Option<T>,
) -> Option<T> {
    let optional_timeout = BLE_DISCOVERY_TIMEOUT.min(Duration::from_secs(2));
    let selector = GattDeviceService::GetDeviceSelectorFromUuid(service_uuid).ok()?;
    let services = DeviceInformation::FindAllAsyncAqsFilter(&selector)
        .ok()?
        .wait_ble_result(optional_timeout, "optional service discovery")
        .ok()?;
    let expected_name = effective_bluetooth_target_name(None);
    for index in 0..services.Size().ok()? {
        let info = services.GetAt(index).ok()?;
        let name = info
            .Name()
            .map(|value| value.to_string_lossy())
            .unwrap_or_default();
        let id = info.Id().ok()?;
        let address_matches = bluetooth_address.is_some_and(|expected_address| {
            parse_bluetooth_address_from_device_id(&id.to_string_lossy())
                .is_some_and(|address| address == expected_address)
        });
        let name_matches = bluetooth_name_matches_expected(&name, &expected_name);
        if !address_matches && !name_matches {
            continue;
        }
        if let Some(expected_address) = bluetooth_address {
            match parse_bluetooth_address_from_device_id(&id.to_string_lossy()) {
                Some(address) if address == expected_address => {}
                Some(address) => {
                    log::debug!(
                        "[embedded-ble] skipping DIS service for address={address:012X}; target={expected_address:012X}"
                    );
                    continue;
                }
                None => {
                    log::debug!(
                        "[embedded-ble] skipping DIS service without parseable address for target={expected_address:012X}"
                    );
                    continue;
                }
            }
        }
        let service = GattDeviceService::FromIdAsync(&id)
            .ok()?
            .wait_ble_result(optional_timeout, "optional service open")
            .ok()?;
        let result = read(&service);
        release_winrt_bluetooth_object(service);
        if result.is_some() {
            return result;
        }
    }
    None
}

fn read_optional_characteristic_bytes(
    device: &BluetoothLEDevice,
    service_uuid: GUID,
    characteristic_uuid: GUID,
) -> Option<Vec<u8>> {
    denzic_ble_windows::read_optional_characteristic_bytes(
        device,
        service_uuid,
        characteristic_uuid,
        &ble_wait_cancel(),
    )
}

fn read_optional_characteristic_from_service_with_timeout(
    service: &GattDeviceService,
    characteristic_uuid: GUID,
    cache_mode: BluetoothCacheMode,
    timeout: Duration,
) -> Option<Vec<u8>> {
    denzic_ble_windows::read_optional_characteristic_from_service_with_timeout(
        service,
        characteristic_uuid,
        cache_mode,
        timeout,
        &ble_wait_cancel(),
    )
}

fn read_optional_characteristic_from_service(
    service: &GattDeviceService,
    characteristic_uuid: GUID,
    cache_mode: BluetoothCacheMode,
) -> Option<Vec<u8>> {
    denzic_ble_windows::read_optional_characteristic_from_service(
        service,
        characteristic_uuid,
        cache_mode,
        &ble_wait_cancel(),
    )
}

include!("ota_open.rs");

fn type_ready_command_bytes() -> Vec<u8> {
    let command = std::env::var(TYPE_READY_COMMAND_ENV)
        .ok()
        .and_then(ota_env_value)
        .unwrap_or_else(|| "TYPE:READY".to_string());
    let command = if command.starts_with("TYPE:READY") {
        command
    } else {
        log::warn!(
            "[embedded-ble] ignoring unsupported {TYPE_READY_COMMAND_ENV}={command:?}; using TYPE:READY"
        );
        "TYPE:READY".to_string()
    };
    let mut bytes = command.into_bytes();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes
}

include!("gatt_open.rs");

fn configured_bluetooth_address_from_env() -> Option<u64> {
    for key in [
        "LISTENER_TYPE_BLE_ADDRESS",
        "LISTENER_TYPE_BLUETOOTH_ADDRESS",
    ] {
        let Ok(value) = std::env::var(key) else {
            continue;
        };
        if let Some(address) = parse_bluetooth_address_hex(&value) {
            return Some(address);
        }
        log::warn!("[embedded-ble] ignoring invalid {key}={value}");
    }
    None
}

fn configured_bluetooth_address() -> Option<u64> {
    configured_bluetooth_address_from_env().or_else(runtime_bluetooth_target_address)
}

pub(super) fn current_notify_keep_address() -> Option<u64> {
    runtime_bluetooth_target_address()
        .or_else(persisted_successful_notify_target_address_for_current)
        .or_else(peek_listener_ota_post_confirm_notify_target_address)
}

pub(super) fn remember_passive_local_pairing_notify_address(address: u64) {
    let target_name = effective_bluetooth_target_name(None);
    remember_recent_pairing_fast_gatt(&target_name, Some(address), Instant::now());
    remember_runtime_bluetooth_target_address_for_current(
        address,
        "passive local Windows reattach fresh HID identity",
    );
    log::info!(
        "[embedded-ble] passive local Windows reattach promoted fresh HID address={} as the immediate notify target target={target_name:?}",
        crate::embedded_ble::format_bluetooth_address(address)
    );
}

fn runtime_bluetooth_target_address() -> Option<u64> {
    let target_name = effective_bluetooth_target_name(None);
    let now = Instant::now();
    let mut slot = RUNTIME_BLUETOOTH_TARGET_ADDRESS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()?;
    let state = slot.as_ref()?.clone();
    if now.saturating_duration_since(state.learned_at) >= state.valid_for {
        *slot = None;
        return None;
    }
    if !bluetooth_name_matches_expected(&state.target_name, &target_name) {
        return None;
    }
    Some(state.address)
}

pub(super) fn verified_bluetooth_target_rename_handoff_address() -> Option<u64> {
    let target_name = effective_bluetooth_target_name(None);
    let now = Instant::now();
    let mut slot = OWNED_BLUETOOTH_RENAME_HANDOFF
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()?;
    let state = slot.as_ref()?.clone();
    if now.saturating_duration_since(state.learned_at) >= state.valid_for {
        *slot = None;
        return None;
    }
    if state.valid_for != BLE_RENAME_ADDRESS_GRACE_WINDOW
        || !bluetooth_name_matches_expected(&state.target_name, &target_name)
    {
        return None;
    }
    log::info!(
        "[embedded-ble] using verified Listener BLE rename handoff address {} target={target_name:?}",
        crate::embedded_ble::format_bluetooth_address(state.address)
    );
    Some(state.address)
}

fn ble_device_state_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Listener Type")
            .join(BLE_DEVICE_STATE_FILE),
    )
}

fn persisted_ble_device_state_address_for_target(
    state: &PersistedBleDeviceState,
    expected_target_name: &str,
) -> Option<u64> {
    let stored_target = state
        .target_name
        .as_deref()
        .and_then(normalize_bluetooth_target_name)?;
    if !bluetooth_name_matches_expected(&stored_target, expected_target_name) {
        return None;
    }
    state
        .last_successful_address
        .as_deref()
        .and_then(parse_bluetooth_address_hex)
}

fn persisted_successful_notify_target_address_for_current() -> Option<u64> {
    if configured_bluetooth_address_from_env().is_some() {
        return None;
    }
    let path = ble_device_state_path()?;
    let text = fs::read_to_string(&path).ok()?;
    let state: PersistedBleDeviceState = serde_json::from_str(&text).ok()?;
    let target_name = effective_bluetooth_target_name(None);
    let address = persisted_ble_device_state_address_for_target(&state, &target_name)?;
    log::info!(
        "[embedded-ble] persisted Listener BLE notify target candidate address={} target={target_name:?}",
        crate::embedded_ble::format_bluetooth_address(address)
    );
    Some(address)
}

/// Return the last notify target learned from a successful session, including
/// across a Type process restart.  The coordinator uses this only to avoid
/// treating a temporarily radio-silent plugged soft-off device as a manual
/// Windows unpair; no pairing prompt or adapter scan is triggered by reading
/// this persisted hint.
pub(super) fn persisted_listener_notify_target_address() -> Option<u64> {
    persisted_successful_notify_target_address_for_current()
}

fn ghost_pairing_prune_state_is_recent_for_keep(
    state: &PersistedBleDeviceState,
    keep: u64,
    now: chrono::DateTime<chrono::Utc>,
    cooldown: Duration,
) -> bool {
    let Some(stored_keep) = state
        .last_ghost_prune_keep_address
        .as_deref()
        .and_then(parse_bluetooth_address_hex)
    else {
        return false;
    };
    if stored_keep != keep {
        return false;
    }
    let Some(timestamp) = state.last_ghost_prune_at.as_deref() else {
        return false;
    };
    let Ok(timestamp) = chrono::DateTime::parse_from_rfc3339(timestamp) else {
        return false;
    };
    let elapsed = now.signed_duration_since(timestamp.with_timezone(&chrono::Utc));
    elapsed < chrono::Duration::zero() || elapsed.to_std().is_ok_and(|elapsed| elapsed < cooldown)
}

fn persisted_ghost_pairing_prune_is_recent_for_keep(keep: u64, cooldown: Duration) -> bool {
    let Some(path) = ble_device_state_path() else {
        return false;
    };
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(state) = serde_json::from_str::<PersistedBleDeviceState>(&text) else {
        return false;
    };
    ghost_pairing_prune_state_is_recent_for_keep(&state, keep, chrono::Utc::now(), cooldown)
}

fn persist_ghost_pairing_prune_completed(keep: u64) {
    let Some(path) = ble_device_state_path() else {
        return;
    };
    let mut state = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<PersistedBleDeviceState>(&text).ok())
        .unwrap_or_default();
    state.last_ghost_prune_at = Some(super::utc_now_rfc3339());
    state.last_ghost_prune_keep_address = Some(crate::embedded_ble::format_bluetooth_address(keep));
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&state) {
        if let Err(err) = fs::write(&path, bytes) {
            log::warn!(
                "[embedded-ble] failed to persist ghost pairing prune cooldown to {}: {err}",
                path.display()
            );
        }
    }
}

fn persist_successful_notify_target_address(address: u64, context: &str) {
    let target_name = effective_bluetooth_target_name(None);
    let Some(path) = ble_device_state_path() else {
        return;
    };
    let persisted_prune = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<PersistedBleDeviceState>(&text).ok())
        .map(|state| {
            (
                state.last_ghost_prune_at,
                state.last_ghost_prune_keep_address,
            )
        })
        .unwrap_or((None, None));
    let state = PersistedBleDeviceState {
        last_successful_address: Some(crate::embedded_ble::format_bluetooth_address(address)),
        target_name: Some(target_name.clone()),
        updated_at: Some(super::utc_now_rfc3339()),
        last_ghost_prune_at: persisted_prune.0,
        last_ghost_prune_keep_address: persisted_prune.1,
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(err) = fs::create_dir_all(parent) {
        log::warn!(
            "[embedded-ble] failed to create BLE device state dir {}: {err}",
            parent.display()
        );
        return;
    }
    let bytes = match serde_json::to_vec_pretty(&state) {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!("[embedded-ble] failed to encode BLE device state: {err}");
            return;
        }
    };
    if let Err(err) = fs::write(&path, bytes) {
        log::warn!(
            "[embedded-ble] failed to persist BLE notify target address to {}: {err}",
            path.display()
        );
        return;
    }
    log::info!(
        "[embedded-ble] persisted Listener BLE notify target address={} target={target_name:?} context={context}",
        crate::embedded_ble::format_bluetooth_address(address)
    );
}

fn has_active_runtime_bluetooth_target_address(now: Instant) -> bool {
    let Ok(mut slot) = RUNTIME_BLUETOOTH_TARGET_ADDRESS
        .get_or_init(|| Mutex::new(None))
        .lock()
    else {
        return false;
    };
    let Some(state) = slot.as_ref() else {
        return false;
    };
    if now.saturating_duration_since(state.learned_at) >= state.valid_for {
        *slot = None;
        return false;
    }
    true
}

fn remember_runtime_bluetooth_target_address_for_name(
    address: u64,
    target_name: &str,
    valid_for: Duration,
    context: &str,
) {
    let Some(target_name) = normalize_bluetooth_target_name(target_name) else {
        return;
    };
    let Ok(mut slot) = RUNTIME_BLUETOOTH_TARGET_ADDRESS
        .get_or_init(|| Mutex::new(None))
        .lock()
    else {
        log::warn!("[embedded-ble] target Bluetooth address slot is poisoned");
        return;
    };
    let unchanged = slot
        .as_ref()
        .is_some_and(|state| state.address == address && state.target_name == target_name);
    *slot = Some(RuntimeBluetoothTargetAddress {
        address,
        target_name: target_name.clone(),
        learned_at: Instant::now(),
        valid_for,
    });
    if !unchanged {
        log::info!(
            "[embedded-ble] remembered Listener BLE address {} for target={target_name:?} context={context}",
            crate::embedded_ble::format_bluetooth_address(address)
        );
    }
}

fn remember_runtime_bluetooth_target_address_for_current(address: u64, context: &str) {
    let target_name = effective_bluetooth_target_name(None);
    remember_runtime_bluetooth_target_address_for_name(
        address,
        &target_name,
        BLE_TARGET_ADDRESS_CACHE_WINDOW,
        context,
    );
}

fn remember_runtime_bluetooth_target_address_for_candidate(
    address: u64,
    candidate_name: &str,
    context: &str,
) {
    let (target_name, update_configured_name) = bluetooth_target_name_for_candidate(
        configured_bluetooth_target_name(),
        normalize_bluetooth_target_name(candidate_name),
    );
    if update_configured_name {
        set_configured_bluetooth_target_name(&target_name);
    }
    remember_runtime_bluetooth_target_address_for_name(
        address,
        &target_name,
        BLE_TARGET_ADDRESS_CACHE_WINDOW,
        context,
    );
}

fn bluetooth_target_name_for_candidate(
    configured_name: Option<String>,
    candidate_name: Option<String>,
) -> (String, bool) {
    match (configured_name, candidate_name) {
        (Some(configured), Some(candidate))
            if bluetooth_name_matches_expected(&configured, DEFAULT_BLUETOOTH_TARGET_NAME)
                && !bluetooth_name_matches_expected(&candidate, DEFAULT_BLUETOOTH_TARGET_NAME) =>
        {
            (candidate, true)
        }
        (Some(configured), _) => (configured, false),
        (None, Some(candidate)) => (candidate, true),
        (None, None) => (DEFAULT_BLUETOOTH_TARGET_NAME.to_string(), false),
    }
}

pub fn set_configured_bluetooth_target_name(name: &str) {
    let Ok(mut slot) = RUNTIME_BLUETOOTH_TARGET_NAME
        .get_or_init(|| Mutex::new(None))
        .lock()
    else {
        log::warn!("[embedded-ble] target Bluetooth name slot is poisoned");
        return;
    };
    *slot = normalize_bluetooth_target_name(name);
}

fn configured_bluetooth_target_name() -> Option<String> {
    for key in [
        "LISTENER_TYPE_BLE_TARGET_NAME",
        "LISTENER_TYPE_BLUETOOTH_TARGET_NAME",
    ] {
        let Ok(value) = std::env::var(key) else {
            continue;
        };
        if let Some(name) = normalize_bluetooth_target_name(&value) {
            return Some(name);
        }
    }
    RUNTIME_BLUETOOTH_TARGET_NAME
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
}

fn effective_bluetooth_target_name(expected_name: Option<&str>) -> String {
    expected_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(configured_bluetooth_target_name)
        .unwrap_or_else(|| DEFAULT_BLUETOOTH_TARGET_NAME.to_string())
}

fn normalize_bluetooth_target_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn push_unique_target_name(names: &mut Vec<String>, name: &str) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    if names
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        return;
    }
    names.push(trimmed.to_string());
}

fn listener_target_names(extra_names: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(name) = configured_bluetooth_target_name() {
        push_unique_target_name(&mut names, &name);
    }
    for name in extra_names {
        push_unique_target_name(&mut names, name);
    }
    if names.is_empty() {
        names.push(DEFAULT_BLUETOOTH_TARGET_NAME.to_string());
    }
    names
}

fn default_target_name_can_accept_candidate(
    expected_name: &str,
    candidate_name: &str,
    address: Option<u64>,
) -> bool {
    address.is_some()
        && bluetooth_name_matches_expected(expected_name, DEFAULT_BLUETOOTH_TARGET_NAME)
        && normalize_bluetooth_target_name(candidate_name).is_some()
        && !bluetooth_name_matches_expected(candidate_name, DEFAULT_BLUETOOTH_TARGET_NAME)
}

fn ble_candidate_allowed(kind: &str, index: u32, name: &str, address: Option<u64>) -> bool {
    let mut address_matched = false;
    if let Some(expected_address) = configured_bluetooth_address_from_env() {
        if address != Some(expected_address) {
            log::info!(
                "[embedded-ble] skipping {kind} candidate index={index} name={name} address={}: pinned env-configured address is {}",
                address
                    .map(crate::embedded_ble::format_bluetooth_address)
                    .unwrap_or_else(|| "-".to_string()),
                crate::embedded_ble::format_bluetooth_address(expected_address)
            );
            return false;
        }
        address_matched = true;
    }

    if !address_matched {
        if let Some(expected_name) = configured_bluetooth_target_name() {
            if !name.trim().eq_ignore_ascii_case(&expected_name) {
                if default_target_name_can_accept_candidate(&expected_name, name, address) {
                    log::warn!(
                        "[embedded-ble] allowing {kind} candidate index={index} name={name:?} address={} because local target is default {expected_name:?}; accepting discovered Listener service name",
                        address
                            .map(crate::embedded_ble::format_bluetooth_address)
                            .unwrap_or_else(|| "-".to_string())
                    );
                    return true;
                }
                if let Some(address) = address {
                    let trusted_addresses = listener_recovery_target_addresses();
                    if trusted_addresses.contains(&address) {
                        log::warn!(
                            "[embedded-ble] allowing {kind} candidate index={index} name={name:?} address={} despite target name {expected_name:?} because Windows PnP/service signature still points to the same Listener address",
                            crate::embedded_ble::format_bluetooth_address(address)
                        );
                        return true;
                    }
                }
                log::info!(
                "[embedded-ble] skipping {kind} candidate index={index} name={name:?} address={}: target name is {expected_name:?}",
                address
                    .map(crate::embedded_ble::format_bluetooth_address)
                    .unwrap_or_else(|| "-".to_string())
            );
                return false;
            }
        }
    }

    true
}

fn read_characteristic_bytes(
    characteristic: &GattCharacteristic,
    cache_mode: BluetoothCacheMode,
    label: &str,
) -> Result<Vec<u8>, String> {
    denzic_ble_windows::read_characteristic_bytes(
        characteristic,
        cache_mode,
        label,
        &ble_wait_cancel(),
    )
}

fn read_characteristic_bytes_with_timeout(
    characteristic: &GattCharacteristic,
    cache_mode: BluetoothCacheMode,
    label: &str,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    denzic_ble_windows::read_characteristic_bytes_with_timeout(
        characteristic,
        cache_mode,
        label,
        timeout,
        &ble_wait_cancel(),
    )
}

fn read_diagnostic_count(characteristic: &GattCharacteristic) -> Result<u32, String> {
    let bytes = read_characteristic_bytes(
        characteristic,
        BluetoothCacheMode::Uncached,
        "diagnostic count",
    )?;
    let text = String::from_utf8(bytes)
        .map_err(|err| format!("BLE diagnostic count was not UTF-8 JSON: {err}"))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|err| format!("BLE diagnostic count JSON parse failed: {err}"))?;
    let count = value
        .get("count")
        .and_then(|count| count.as_u64())
        .ok_or_else(|| "BLE diagnostic count JSON missing numeric count".to_string())?;
    u32::try_from(count).map_err(|_| format!("BLE diagnostic count too large: {count}"))
}

fn write_diagnostic_control(
    characteristic: &GattCharacteristic,
    payload: &str,
    timeout: Duration,
    op: &str,
) -> Result<(), String> {
    write_gatt_value_with_timeout(
        characteristic,
        payload.as_bytes(),
        GattWriteOption::WriteWithResponse,
        timeout,
        &format!("diagnostic control {op}"),
    )?;
    Ok(())
}

fn receive_diagnostic_chunk_packet(
    rx: &mpsc::Receiver<Vec<u8>>,
    offset: usize,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    // Firmware37's ble_diag_log_on_gap_subscribe/on_gap_mtu reuse this
    // diagnostic data characteristic for the OTA generation-ready marker.
    // It is not a log header. Ignore only that exact protocol-v1 marker;
    // all other packets still undergo the original offset/length/CRC checks.
    const OTA_READY: &[u8] = b"DOTA_READY_V1";
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!("BLE diagnostic notification timed out at offset {offset}"));
        }
        let packet = rx.recv_timeout(remaining).map_err(|err| {
            format!("BLE diagnostic notification timed out at offset {offset}: {err}")
        })?;
        if packet.as_slice() == OTA_READY {
            continue; // An out-of-band marker does not renew the read deadline.
        }
        return Ok(packet);
    }
}

fn parse_diagnostic_chunk(
    packet: &[u8],
    host_offset: usize,
) -> Result<(u16, u32, u32, &[u8]), String> {
    let chunk = denzic_observability_v1_core::parse_diag_log_chunk(packet).map_err(|err| {
        match err {
            denzic_observability_v1_core::DiagLogChunkError::TooShort { packet_len } => {
                format!(
                    "BLE diagnostic notification too short at offset {host_offset}: {packet_len} bytes"
                )
            }
            denzic_observability_v1_core::DiagLogChunkError::EmptyChunk => {
                format!("BLE diagnostic empty chunk at offset {host_offset}")
            }
            denzic_observability_v1_core::DiagLogChunkError::PayloadLengthMismatch {
                event_count,
                actual,
                expected,
            } => format!(
                "BLE diagnostic chunk payload length mismatch: offset={host_offset} count={event_count} bytes={actual} expected={expected}"
            ),
        }
    })?;
    Ok((
        chunk.event_count,
        chunk.global_offset,
        chunk.events_crc32,
        chunk.payload,
    ))
}

fn write_cccd_notify_with_retry(
    capture_id: u64,
    label: &str,
    characteristic: &GattCharacteristic,
    timeout: Duration,
    recovery_probe_address: Option<u64>,
) -> Result<GattCommunicationStatus, String> {
    let recovery_error =
        |err: &str| cccd_notify_recovery_pairing_error(err, recovery_probe_address);
    denzic_ble_windows::write_cccd_with_retry(
        label,
        capture_id,
        characteristic,
        GattClientCharacteristicConfigurationDescriptorValue::Notify,
        timeout,
        &CCCD_ENABLE_RETRY_DELAYS,
        Some(&recovery_error),
    )
}

fn cccd_notify_recovery_pairing_error(
    err: &str,
    recovery_probe_address: Option<u64>,
) -> Option<String> {
    if !err.contains("0x800704C7") {
        return None;
    }
    let address = recovery_probe_address?;
    let recovery_advertisement_visible =
        recovery_swift_pair_advertisement_visible_for_persisted_address(address);
    let action = denzic_ble_pairing::decide_host_recovery(denzic_ble_pairing::HostRecoveryInput {
        link_ready: false,
        pairing_present: false,
        recovery_advertisement_visible,
        retry_budget_remaining: true,
    });
    if action != denzic_ble_pairing::HostRecoveryAction::RequestAutomaticPair {
        return None;
    }
    Some(format!(
        "Listener recovery Swift Pair advertisement visible for notify CCCD address {address:012X} after {err}; missing pairing must use Type automatic PairAsync recovery before declaring notify ready"
    ))
}

fn write_cccd_indicate_with_retry(
    transfer_id: u64,
    label: &str,
    characteristic: &GattCharacteristic,
    timeout: Duration,
) -> Result<GattCommunicationStatus, String> {
    denzic_ble_windows::write_cccd_with_retry(
        label,
        transfer_id,
        characteristic,
        GattClientCharacteristicConfigurationDescriptorValue::Indicate,
        timeout,
        &CCCD_ENABLE_RETRY_DELAYS,
        None,
    )
}

trait AsyncOperationTimeoutExt<T: windows::core::RuntimeType> {
    fn wait_ble_result(self, timeout: Duration, label: &str) -> Result<T, String>;
}

impl<T: windows::core::RuntimeType> AsyncOperationTimeoutExt<T> for IAsyncOperation<T> {
    fn wait_ble_result(self, timeout: Duration, label: &str) -> Result<T, String> {
        wait_async_operation(self, timeout, label)
    }
}

fn wait_async_operation<T: windows::core::RuntimeType>(
    operation: IAsyncOperation<T>,
    timeout: Duration,
    label: &str,
) -> Result<T, String> {
    denzic_ble_windows::wait_async_operation_with_cancel(
        operation,
        timeout,
        label,
        &ble_wait_cancel(),
    )
}

#[derive(Default)]
struct BleCaptureGateState {
    next_session_id: u64,
    last_closed_at: Option<Instant>,
}

fn capture_gate() -> &'static Mutex<BleCaptureGateState> {
    static GATE: OnceLock<Mutex<BleCaptureGateState>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(BleCaptureGateState::default()))
}

struct BleCaptureGuard {
    guard: MutexGuard<'static, BleCaptureGateState>,
    session_id: u64,
    started_at: Instant,
}

impl BleCaptureGuard {
    fn enter(idle_timeout: Option<Duration>) -> Result<Self, String> {
        let mut guard = capture_gate()
            .lock()
            .map_err(|_| "BLE capture gate is poisoned".to_string())?;
        if let Some(last_closed_at) = guard.last_closed_at {
            let elapsed = last_closed_at.elapsed();
            if elapsed < RECONNECT_COOLDOWN {
                let delay = RECONNECT_COOLDOWN - elapsed;
                log::info!(
                    "[embedded-ble] waiting {} ms before reconnect after previous capture cleanup",
                    delay.as_millis()
                );
                std::thread::sleep(delay);
            }
        }
        guard.next_session_id = guard.next_session_id.wrapping_add(1);
        if guard.next_session_id == 0 {
            guard.next_session_id = 1;
        }
        let session_id = guard.next_session_id;
        match idle_timeout {
            Some(timeout) => log::info!(
                "[embedded-ble] capture #{session_id}: opening serialized BLE notify session timeout_ms={}",
                timeout.as_millis()
            ),
            None => log::info!(
                "[embedded-ble] capture #{session_id}: opening serialized BLE notify session timeout_ms=none"
            ),
        }
        NOTIFY_CAPTURE_SESSION_ACTIVE.store(true, Ordering::SeqCst);
        Ok(Self {
            guard,
            session_id,
            started_at: Instant::now(),
        })
    }

    fn session_id(&self) -> u64 {
        self.session_id
    }
}

impl Drop for BleCaptureGuard {
    fn drop(&mut self) {
        let elapsed_ms = self.started_at.elapsed().as_millis();
        self.guard.last_closed_at = Some(Instant::now());
        NOTIFY_CAPTURE_SESSION_ACTIVE.store(false, Ordering::SeqCst);
        log::info!(
            "[embedded-ble] capture #{}: released BLE notify session after {} ms",
            self.session_id,
            elapsed_ms
        );
    }
}

struct OpenNotifyTarget {
    characteristic: GattCharacteristic,
    control: Option<GattCharacteristic>,
    service: Option<GattDeviceService>,
    session: Option<GattSession>,
    device: Option<BluetoothLEDevice>,
    bluetooth_address: Option<u64>,
    post_ota_preserved_cccd: bool,
}

struct OpenAudioControlTarget {
    control: GattCharacteristic,
    service: Option<GattDeviceService>,
    session: Option<GattSession>,
    device: Option<BluetoothLEDevice>,
}

struct OpenEmbeddedAudioStatusTarget {
    service: GattDeviceService,
    device: Option<BluetoothLEDevice>,
}

struct PreparedNotifyCharacteristic {
    characteristic: GattCharacteristic,
    control: Option<GattCharacteristic>,
    session: Option<GattSession>,
}

struct PreparedAudioControlCharacteristic {
    control: GattCharacteristic,
    session: Option<GattSession>,
}

struct OpenDiagnosticTarget {
    control: GattCharacteristic,
    data: GattCharacteristic,
    count: GattCharacteristic,
    service: Option<GattDeviceService>,
    session: Option<GattSession>,
    device: Option<BluetoothLEDevice>,
}

enum DiagnosticTargetCandidate {
    Device { label: String, address: u64 },
    Service { label: String, id: HSTRING },
}

impl DiagnosticTargetCandidate {
    fn label(&self) -> &str {
        match self {
            DiagnosticTargetCandidate::Device { label, .. }
            | DiagnosticTargetCandidate::Service { label, .. } => label,
        }
    }

    fn open(&self) -> Result<OpenDiagnosticTarget, String> {
        match self {
            DiagnosticTargetCandidate::Device { address, .. } => {
                open_diagnostic_target_for_device(*address)
            }
            DiagnosticTargetCandidate::Service { id, .. } => open_diagnostic_target_for_service(id),
        }
    }
}

struct PreparedDiagnosticCharacteristics {
    control: GattCharacteristic,
    data: GattCharacteristic,
    count: GattCharacteristic,
    session: Option<GattSession>,
}

impl Drop for OpenListenerOtaV1Target {
    fn drop(&mut self) {
        if let Some(request) = self.throughput_request.take() {
            request.close("target_drop");
        }
        if let Some(session) = self.session.take() {
            release_gatt_maintain_request(&session, "Listener OTA target drop");
            release_winrt_bluetooth_object(session);
        }
        if let Some(service) = self.service.take() {
            release_winrt_bluetooth_object(service);
        }
        if let Some(device) = self.device.take() {
            release_winrt_bluetooth_object(device);
        }
    }
}

impl Drop for OpenAudioControlTarget {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            release_gatt_maintain_request(&session, "audio control target drop");
            release_winrt_bluetooth_object(session);
        }
        if let Some(service) = self.service.take() {
            release_winrt_bluetooth_object(service);
        }
        if let Some(device) = self.device.take() {
            release_winrt_bluetooth_object(device);
        }
    }
}

impl Drop for OpenDiagnosticTarget {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            release_gatt_maintain_request(&session, "diagnostic target drop");
            release_winrt_bluetooth_object(session);
        }
        if let Some(service) = self.service.take() {
            release_winrt_bluetooth_object(service);
        }
        if let Some(device) = self.device.take() {
            release_winrt_bluetooth_object(device);
        }
    }
}

struct DiagnosticNotifyCleanup {
    target: OpenDiagnosticTarget,
    token: Option<EventRegistrationToken>,
    notify_disabled: bool,
}

impl DiagnosticNotifyCleanup {
    fn new(target: OpenDiagnosticTarget) -> Self {
        Self {
            target,
            token: None,
            notify_disabled: false,
        }
    }

    fn set_token(&mut self, token: EventRegistrationToken) {
        self.token = Some(token);
    }

    fn disable_notify(&mut self) {
        if self.notify_disabled {
            return;
        }
        if let Some(token) = self.token.take() {
            if let Err(err) = self.target.data.RemoveValueChanged(token) {
                log::warn!(
                    "[embedded-ble] diagnostic log ValueChanged handler remove failed: {err}"
                );
            }
        }
        match self
            .target
            .data
            .WriteClientCharacteristicConfigurationDescriptorWithResultAsync(
                GattClientCharacteristicConfigurationDescriptorValue::None,
            ) {
            Ok(operation) => {
                if let Err(err) =
                    wait_gatt_write_result(operation, Duration::from_secs(2), "diagnostic CCCD")
                {
                    log::warn!("[embedded-ble] diagnostic log CCCD disable skipped: {err}");
                }
            }
            Err(err) => {
                log::warn!(
                    "[embedded-ble] diagnostic log CCCD disable operation could not start: {err}"
                );
            }
        }
        self.notify_disabled = true;
    }
}

impl Drop for DiagnosticNotifyCleanup {
    fn drop(&mut self) {
        self.disable_notify();
    }
}

struct NotifyCleanup {
    capture_id: u64,
    target: OpenNotifyTarget,
    token: Option<EventRegistrationToken>,
    connection_status_token: Option<EventRegistrationToken>,
    session_status_token: Option<EventRegistrationToken>,
    audio_control_registration: Option<ActiveAudioControlRegistration>,
    pending_audio_control: Option<PendingAudioControlWrite>,
    queued_processing_hint: Option<AudioControlRequest>,
    type_heartbeat_preempted: Option<BackgroundTypeControlKind>,
    type_heartbeat_open: bool,
    pending_type_heartbeat: Option<PendingTypeHeartbeat>,
    lossless_recovery_pending: bool,
    notify_disabled: bool,
    skip_explicit_target_close: bool,
}

impl NotifyCleanup {
    fn new(capture_id: u64, target: OpenNotifyTarget) -> Self {
        Self {
            capture_id,
            target,
            token: None,
            connection_status_token: None,
            session_status_token: None,
            audio_control_registration: None,
            pending_audio_control: None,
            queued_processing_hint: None,
            type_heartbeat_preempted: None,
            type_heartbeat_open: false,
            pending_type_heartbeat: None,
            lossless_recovery_pending: false,
            notify_disabled: false,
            skip_explicit_target_close: false,
        }
    }

    fn set_token(&mut self, token: EventRegistrationToken) {
        self.token = Some(token);
    }

    fn set_connection_status_token(&mut self, token: EventRegistrationToken) {
        self.connection_status_token = Some(token);
    }

    fn set_session_status_token(&mut self, token: EventRegistrationToken) {
        self.session_status_token = Some(token);
    }

    fn set_audio_control_registration(&mut self, registration: ActiveAudioControlRegistration) {
        self.audio_control_registration = Some(registration);
    }

    fn mark_type_heartbeat_open(&mut self) {
        self.type_heartbeat_open = true;
        self.mark_control_readiness(CaptureControlState::Ready);
    }

    fn mark_control_readiness(&self, state: CaptureControlState) {
        if let Some(registration) = self.audio_control_registration.as_ref() {
            registration.readiness.transition(state);
        }
    }

    fn defer_type_heartbeat_bye_until_processing_done(&mut self) {
        self.type_heartbeat_open = false;
    }

    fn abandon_poisoned_post_ota_target(&mut self) {
        self.skip_explicit_target_close = true;
        self.finish(NotifyCccdTeardown::LeaveEnabled);
    }

    fn write_type_heartbeat(&self, command: &[u8], label: &str) -> Result<(), String> {
        let Some(control) = self.target.control.as_ref() else {
            return Err("audio control unavailable".to_string());
        };
        let write_option = type_heartbeat_write_option(control, label);

        let timeout = if self.target.post_ota_preserved_cccd && label == "Type heartbeat ready" {
            POST_OTA_TYPE_READY_WRITE_TIMEOUT
        } else {
            TYPE_HEARTBEAT_WRITE_TIMEOUT
        };
        match write_gatt_value_with_timeout(control, command, write_option, timeout, label) {
            Ok(_) => {
                if label == "Type heartbeat" {
                    log::debug!("[embedded-ble] capture #{}: {label} sent", self.capture_id);
                } else {
                    log::info!("[embedded-ble] capture #{}: {label} sent", self.capture_id);
                }
                Ok(())
            }
            Err(err) => Err(format!("{label} failed: {err}")),
        }
    }

    fn begin_background_type_control(&mut self, kind: BackgroundTypeControlKind) -> Result<(), String> {
        if self.pending_type_heartbeat.is_some() {
            return Ok(());
        }
        let control = self.target.control.as_ref()
            .ok_or_else(|| format!("{} audio control unavailable", kind.label()))?;
        let operation = start_gatt_write_with_option_async(
            control,
            kind.command(),
            if kind == BackgroundTypeControlKind::HeartbeatRecheck {
                GattWriteOption::WriteWithResponse
            } else {
                type_heartbeat_write_option(control, kind.label())
            },
            kind.label(),
        )?;
        self.pending_type_heartbeat = Some(PendingTypeHeartbeat {
            operation,
            started_at: Instant::now(),
            kind,
        });
        Ok(())
    }

    fn poll_periodic_type_heartbeat(&mut self) -> Option<(BackgroundTypeControlKind, Result<(), String>)> {
        let pending = self.pending_type_heartbeat.as_ref()?;
        let outcome = pending.poll()?;
        let kind = pending.kind;
        self.pending_type_heartbeat.take();
        Some((kind, outcome))
    }

    fn preempt_background_type_control(&mut self) {
        if let Some(pending) = self.pending_type_heartbeat.take() {
            match pending.kind {
                BackgroundTypeControlKind::Heartbeat | BackgroundTypeControlKind::HeartbeatRecheck => {
                    self.type_heartbeat_preempted = Some(pending.kind);
                }
                BackgroundTypeControlKind::LosslessRecovery => self.lossless_recovery_pending = true,
            }
            log::info!("[embedded-ble] capture #{}: pending {} preempted by active audio control", self.capture_id, pending.kind.label());
            // PendingTypeHeartbeat::drop cancels/closes only this operation.
            // Never synchronously wait for optional capability completion here.
        }
    }

    fn schedule_lossless_capability_recovery(&mut self, active_session: bool) {
        if !self.lossless_recovery_pending || active_session
            || self.pending_type_heartbeat.is_some() || self.has_pending_audio_control()
        {
            return;
        }
        self.lossless_recovery_pending = false;
        if let Err(err) = self.begin_background_type_control(BackgroundTypeControlKind::LosslessRecovery) {
            log::warn!("[embedded-ble] capture #{}: lossless audio capability recovery could not start; firmware will retain raw PCM: {err}", self.capture_id);
        }
    }

    fn write_ec11_recovery_acknowledgement(&self) -> Result<(), String> {
        let Some(control) = self.target.control.as_ref() else {
            return Err("audio control unavailable".to_string());
        };
        write_audio_control_value_with_timeout(
            control,
            super::EC11_HARDWARE_RECOVERY_ACK,
            EC11_HARDWARE_RECOVERY_ACK_WRITE_TIMEOUT,
            "EC11 recovery acknowledgement",
        )
    }

    fn write_ec11_recovery_prepare_acknowledgement(&self) -> Result<(), String> {
        let Some(control) = self.target.control.as_ref() else {
            return Err("audio control unavailable".to_string());
        };
        write_audio_control_value_with_timeout(
            control,
            super::EC11_HARDWARE_RECOVERY_PREPARE_ACK,
            EC11_HARDWARE_RECOVERY_ACK_WRITE_TIMEOUT,
            "EC11 recovery pre-authorization acknowledgement",
        )
    }

    fn disable_notify(&mut self) {
        self.finish(NotifyCccdTeardown::Disable);
    }

    fn finish_after_caller_cancel(
        &mut self,
        terminal_behavior: CaptureTerminalBehavior,
        controlled_connection_handoff: bool,
    ) {
        let teardown = NotifyCccdTeardown::for_capture_cancel(
            terminal_behavior,
            ble_ota_process_mutex_busy(),
            controlled_connection_handoff,
        );
        self.finish(teardown);
    }

    fn finish(&mut self, teardown: NotifyCccdTeardown) {
        // Revoke control readiness before BYE/CCCD/WinRT teardown can block.
        self.mark_control_readiness(CaptureControlState::Closed);
        // An old pending HB must not renew readiness after BYE or an OTA handoff.
        self.pending_type_heartbeat.take();
        self.preempt_processing_hint_write();
        if let Some(hint) = self.queued_processing_hint.take() {
            hint.skip_processing_hint();
        }
        if let Some(pending) = self.pending_audio_control.take() {
            pending.finish(Err(
                "active Listener BLE audio control capture closed".to_string(),
            ));
        }
        if self.notify_disabled {
            return;
        }
        if self.type_heartbeat_open {
            // Exclusive OTA already sent TYPE:OTA to latch the Type-ready LED lease.
            // A BYE here races firmware OTA-hold handling and can drop the lease early
            // (owner 2026-07-28: find-Type LED during bulk transfer / pause handoff).
            if ble_ota_process_mutex_busy() || matches!(teardown, NotifyCccdTeardown::LeaveEnabled)
            {
                log::info!(
                    "[embedded-ble] capture #{}: skipping TYPE:BYE during OTA/controlled handoff (preserve Type OTA LED lease)",
                    self.capture_id
                );
            } else {
                let _ = self.write_type_heartbeat(b"TYPE:BYE\n", "Type heartbeat bye");
            }
            self.type_heartbeat_open = false;
        }
        self.remove_status_handlers();
        self.remove_handler();
        match teardown {
            NotifyCccdTeardown::Disable => {
                log::info!(
                    "[embedded-ble] capture #{}: disabling notify CCCD",
                    self.capture_id
                );
                match self
                    .target
                    .characteristic
                    .WriteClientCharacteristicConfigurationDescriptorWithResultAsync(
                        GattClientCharacteristicConfigurationDescriptorValue::None,
                    ) {
                    Ok(operation) => {
                        match wait_gatt_write_result(operation, Duration::from_secs(2), "CCCD")
                        {
                            Ok(status) => log::info!(
                                "[embedded-ble] capture #{}: notify CCCD disabled status={status:?}",
                                self.capture_id
                            ),
                            Err(err) => log::warn!(
                                "[embedded-ble] capture #{}: notify CCCD disable skipped: {err}",
                                self.capture_id
                            ),
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            "[embedded-ble] capture #{}: notify CCCD disable operation could not start: {err}",
                            self.capture_id
                        );
                    }
                }
            }
            NotifyCccdTeardown::LeaveEnabled => {
                log::info!(
                    "[embedded-ble] capture #{}: leaving notify CCCD enabled for controlled connection handoff",
                    self.capture_id
                );
            }
        }
        let _ = self.audio_control_registration.take();
        self.notify_disabled = true;
    }

    fn preempt_processing_hint_write(&mut self) {
        if self.pending_audio_control.as_ref().is_some_and(PendingAudioControlWrite::is_processing_hint) {
            if let Some(pending) = self.pending_audio_control.take() {
                // The write may already have reached the device. Report that
                // ownership was superseded without replaying it via USB.
                pending.finish(Err(PROCESSING_HINT_SUPERSEDED.to_owned()));
            }
        }
    }

    fn next_audio_control_request(
        &mut self,
        rx: &mpsc::Receiver<AudioControlRequest>,
        heartbeat_due: bool,
    ) -> Option<AudioControlRequest> {
        while let Some(request) = next_live_audio_control_request(rx) {
            if !request.is_processing_hint() {
                return Some(request);
            }
            // These hints report the latest presentation state; keep only
            // the latest queued state while the channel is in use.
            if let Some(previous) = self.queued_processing_hint.replace(request) {
                previous.skip_processing_hint();
            }
        }
        if heartbeat_due || self.pending_type_heartbeat.is_some() || self.pending_audio_control.is_some() {
            return None;
        }
        self.queued_processing_hint.take().filter(audio_control_request_is_live)
    }

    fn poll_audio_control_requests(
        &mut self,
        rx: &mpsc::Receiver<AudioControlRequest>,
        heartbeat_due: bool,
    ) {
        poll_pending_audio_control_write(&mut self.pending_audio_control, self.target.control.as_ref());
        if self.pending_audio_control.as_ref().is_some_and(|write| !write.is_processing_hint()) {
            return;
        }
        if heartbeat_due {
            self.preempt_processing_hint_write();
        }

        while let Some(request) = self.next_audio_control_request(rx, heartbeat_due) {
            if request.bytes == b"TYPE:OTA\n"
                && !ota_control_dispatch_allowed(self.capture_id)
            {
                let _ = request.result_tx.send(Err(
                    "Listener OTA handoff capture lost control readiness before dispatch".to_string(),
                ));
                continue;
            }
            if !request.is_processing_hint() {
                self.preempt_processing_hint_write();
                if let Some(hint) = self.queued_processing_hint.take() {
                    hint.skip_processing_hint();
                }
                self.preempt_background_type_control();
            }
            let queued_ms = request.queued_at.elapsed().as_millis();
            if request.label == "audio control stop" || queued_ms >= 50 {
                log::info!(
                    "[embedded-ble] active audio control dispatch label={} queued_ms={}",
                    request.label,
                    queued_ms
                );
            }
            let Some(control) = self.target.control.as_ref() else {
                let _ = request.result_tx.send(Err(
                    "active Listener BLE capture has no audio control characteristic".to_string(),
                ));
                continue;
            };
            match PendingAudioControlWrite::start(control, request) {
                Ok(pending) => self.pending_audio_control = Some(pending),
                Err((request, err)) => {
                    let _ = request.result_tx.send(Err(err));
                    continue;
                }
            }
            break;
        }
    }

    fn has_pending_audio_control(&self) -> bool {
        self.pending_audio_control.is_some()
    }

    fn pending_audio_control_deadline(&self) -> Option<Instant> {
        self.pending_audio_control
            .as_ref()
            .map(|pending| pending.deadline_at)
    }

    fn take_type_heartbeat_preempted(&mut self) -> Option<BackgroundTypeControlKind> {
        if self.pending_audio_control.is_none() {
            self.type_heartbeat_preempted.take()
        } else {
            None
        }
    }

    fn log_embedded_audio_status_snapshot(&self, label: &str) {
        let Some(service) = self.target.service.as_ref() else {
            log::warn!(
                "[embedded-ble] capture #{}: {label} status snapshot unavailable: service not retained",
                self.capture_id
            );
            return;
        };
        let status = read_embedded_audio_status_from_service(service);
        log::info!(
            "[embedded-ble] capture #{}: {label} status readiness={:?} capabilities={:?}",
            self.capture_id,
            status.readiness,
            status.capabilities
        );
    }

    fn remove_status_handlers(&mut self) {
        if let Some(token) = self.connection_status_token.take() {
            if let Some(device) = self.target.device.as_ref() {
                match device.RemoveConnectionStatusChanged(token) {
                    Ok(()) => log::info!(
                        "[embedded-ble] capture #{}: connection status handler removed",
                        self.capture_id
                    ),
                    Err(err) => log::warn!(
                        "[embedded-ble] capture #{}: connection status handler remove failed: {err}",
                        self.capture_id
                    ),
                }
            }
        }
        if let Some(token) = self.session_status_token.take() {
            if let Some(session) = self.target.session.as_ref() {
                match session.RemoveSessionStatusChanged(token) {
                    Ok(()) => log::info!(
                        "[embedded-ble] capture #{}: GATT session status handler removed",
                        self.capture_id
                    ),
                    Err(err) => log::warn!(
                        "[embedded-ble] capture #{}: GATT session status handler remove failed: {err}",
                        self.capture_id
                    ),
                }
            }
        }
    }

    fn remove_handler(&mut self) {
        if let Some(token) = self.token.take() {
            match self.target.characteristic.RemoveValueChanged(token) {
                Ok(()) => log::info!(
                    "[embedded-ble] capture #{}: ValueChanged handler removed",
                    self.capture_id
                ),
                Err(err) => log::warn!(
                    "[embedded-ble] capture #{}: ValueChanged handler remove failed: {err}",
                    self.capture_id
                ),
            }
        }
    }
}

fn type_heartbeat_write_option(control: &GattCharacteristic, _label: &str) -> GattWriteOption {
    let Ok(properties) = control.CharacteristicProperties() else {
        return GattWriteOption::WriteWithResponse;
    };
    type_heartbeat_write_option_from_properties(properties)
}

fn type_heartbeat_write_option_from_properties(
    properties: GattCharacteristicProperties,
) -> GattWriteOption {
    if properties.contains(GattCharacteristicProperties::WriteWithoutResponse) {
        GattWriteOption::WriteWithoutResponse
    } else {
        GattWriteOption::WriteWithResponse
    }
}

fn write_audio_control_value_with_timeout(
    control: &GattCharacteristic,
    bytes: &[u8],
    timeout: Duration,
    label: &str,
) -> Result<(), String> {
    let (primary, fallback) = audio_control_write_options(control, bytes, label)?;
    match write_gatt_value_with_timeout(control, bytes, primary, timeout, label) {
        Ok(_) => Ok(()),
        Err(primary_err) => {
            let Some(fallback) = fallback else {
                return Err(primary_err);
            };
            log::warn!(
                "[embedded-ble] {label} failed with {primary:?}: {primary_err}; retrying with {fallback:?}"
            );
            write_gatt_value_with_timeout(control, bytes, fallback, timeout, label)
                .map(|_| ())
                .map_err(|fallback_err| {
                    format!(
                        "{primary_err}; fallback {fallback:?} for {label} also failed: {fallback_err}"
                    )
                })
        }
    }
}

fn audio_control_write_options(
    control: &GattCharacteristic,
    bytes: &[u8],
    label: &str,
) -> Result<(GattWriteOption, Option<GattWriteOption>), String> {
    let properties = control
        .CharacteristicProperties()
        .map_err(|err| format!("BLE {label} characteristic properties read failed: {err}"))?;
    audio_control_write_options_from_properties(properties, audio_control_write_policy(bytes))
        .ok_or_else(|| {
            "BLE audio control characteristic must support Write or WriteWithoutResponse."
                .to_string()
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AudioControlWritePolicy {
    LowLatency,
    Reliable,
}

fn audio_control_write_policy(bytes: &[u8]) -> AudioControlWritePolicy {
    if bytes == b"VREC:TOGGLE\n"
        || bytes == b"VREC:STOP\n"
        || bytes == b"VREC:SPEECH\n"
        || bytes == super::EC11_HARDWARE_RECOVERY_ACK
        || bytes == super::EC11_HARDWARE_RECOVERY_PREPARE_ACK
    {
        AudioControlWritePolicy::LowLatency
    } else {
        AudioControlWritePolicy::Reliable
    }
}

fn audio_control_write_options_from_properties(
    properties: GattCharacteristicProperties,
    policy: AudioControlWritePolicy,
) -> Option<(GattWriteOption, Option<GattWriteOption>)> {
    let supports_write = properties.contains(GattCharacteristicProperties::Write);
    let supports_without_response =
        properties.contains(GattCharacteristicProperties::WriteWithoutResponse);
    if policy == AudioControlWritePolicy::LowLatency && supports_without_response {
        return Some((
            GattWriteOption::WriteWithoutResponse,
            supports_write.then_some(GattWriteOption::WriteWithResponse),
        ));
    }
    if supports_write {
        return Some((
            GattWriteOption::WriteWithResponse,
            supports_without_response.then_some(GattWriteOption::WriteWithoutResponse),
        ));
    }
    if supports_without_response {
        return Some((GattWriteOption::WriteWithoutResponse, None));
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NotifyCccdTeardown {
    Disable,
    LeaveEnabled,
}

impl NotifyCccdTeardown {
    fn for_probe_success() -> Self {
        Self::Disable
    }

    fn for_capture_cancel(
        terminal_behavior: CaptureTerminalBehavior,
        ota_process_busy: bool,
        controlled_connection_handoff: bool,
    ) -> Self {
        if terminal_behavior == CaptureTerminalBehavior::ContinueListening
            && (ota_process_busy || controlled_connection_handoff)
        {
            Self::LeaveEnabled
        } else {
            Self::Disable
        }
    }
}

impl Drop for NotifyCleanup {
    fn drop(&mut self) {
        self.disable_notify();
        if self.skip_explicit_target_close {
            if let Some(session) = self.target.session.take() {
                release_gatt_maintain_request(
                    &session,
                    "poisoned notify target drop without Close",
                );
            }
            log::info!(
                "[embedded-ble] capture #{}: dropping poisoned post-OTA target without synchronous WinRT Close",
                self.capture_id
            );
            return;
        }
        if let Some(session) = self.target.session.take() {
            release_gatt_maintain_request(&session, "notify target drop");
            release_winrt_bluetooth_object(session);
        }
        if let Some(service) = self.target.service.take() {
            release_winrt_bluetooth_object(service);
        }
        if let Some(device) = self.target.device.take() {
            release_winrt_bluetooth_object(device);
        }
    }
}

#[cfg(test)]
#[path = "../windows_ble_tests.rs"]
mod tests;
