# ADR-0002: Bluetooth stack and Trainer abstraction (FE-C first)

- **Status:** Proposed, Amended (#54, #250, #264, #266, #435, #588, #589, #585); amendment #801 accepted 2026-12-04 (§6.1)
- **Date:** 2026-10-13
- **Issue:** #27 (decides the design questions of #23); amendment #54 (trainer-following state machine, §4.4.1); amendment #435 (connection lifecycle, §5.1); amendment #585 (eased ERG target, §7.10); amendment #610 (phase-locked page-71 request, §4.4, proposed); amendment #801 (observed resume after a link drop, §6.1, accepted 2026-12-04)
- **Related:** ADR-0001 (crate layout, clock, testing), `spec/TRAINER-BLE.md`

## 1. Context

The owner's trainer is a Tacx NEO gen 1 (`Tacx Neo 55624`, firmware 0.7.4, hardware rev 0). The probe of
2026-10-13 (`spec/TRAINER-BLE.md`) found **no FTMS (0x1826)** on either firmware. The NEO exposes:

| Service | Characteristics | Role in crank |
|---|---|---|
| `6e40fec1-b5a3-f393-e0a9-e50e24dcca9e` Tacx FE-C over BLE | `…fec2` notify (trainer → app), `…fec3` write / write-without-response (app → trainer) | control + telemetry |
| `0x1818` Cycling Power | 2A63 Measurement, 2A64 Vector, 2A65 Feature, 2A5D Location, 2A66 Control Point | not used during FE-C rides (§5) |
| `0x1816` Cycling Speed & Cadence | 2A5B, 2A5C, 2A5D | not used |
| `0x180A` Device Information | manufacturer, model, serial, hw/fw revision | pairing memory, diagnostics |
| `669aa501-0c08-969e-e211-86ad5062675f` | `669aac01…` | unknown Tacx service, never touched |

Constraints: only one BLE central can be connected to the NEO at a time; the core must ride headless
(CLI, tests) as well as in the app (ADR-0001 §2); macOS gates Bluetooth per signed identity (TCC); agents
on the shared host [mac-studio] are denied Bluetooth inside flock panes, so hardware runs go through an Alacritty
window and need the owner for anything involving pedalling.

## 2. Decision: BLE library and where the stack runs

**btleplug** (0.13.5, released 2026-10-10 on crates.io) in the Rust core, crate `crank-ble`. The UI
never talks to Bluetooth; it sees device state through the window's snapshot channel (`UiFrame.devices`, ADR-0001
§4.3, #588) and device commands (ADR-0001 §4). The CLI uses the same crate, so `crank ride` works with a real trainer.

Facts used for the decision (btleplug README, https://github.com/deviceplug/btleplug):

- Central role only (enough: crank is always the central). Device enumeration and service/characteristic
  discovery work on Linux, Windows, macOS 10.15+, iOS and Android; read, write, notify are implemented on
  all of them.
- macOS apps need `NSBluetoothAlwaysUsageDescription`; command-line tools need the terminal to hold the
  Bluetooth grant.
- On Linux, BlueZ merges discovery filters across D-Bus clients, so scan results must be post-filtered;
  crank always post-filters by service UUID (§5).
- `adapter_address()` is `None` on CoreBluetooth; peripheral ids on macOS are per-host CoreBluetooth UUIDs,
  not MAC addresses (affects pairing memory, §5).

Rejected:

| Alternative | Why rejected |
|---|---|
| `tauri-plugin-blec` 0.17 (btleplug underneath on desktop/iOS, own Android backend; JS API plus a host-agnostic `blec` crate) | A wrapper over btleplug whose main value is a frontend JS API we don't want (BLE in the UI would leave CLI/MCP unable to ride). Its Android backend is the reason to revisit if Android ever enters scope. |
| `bluest` 0.6.9 | Last release 2025-06; no Android; smaller user base (75k downloads vs 1.7M). No capability we need that btleplug lacks. |
| CoreBluetooth directly via `objc2` | macOS-only and duplicates what btleplug wraps; Windows/Linux (#41) would need a second stack. |
| Web Bluetooth in the webview | WebKit (WKWebView, which Tauri uses on macOS) does not implement Web Bluetooth (MDN compatibility table, https://developer.mozilla.org/en-US/docs/Web/API/Web_Bluetooth_API). |

## 3. Decision: the device abstraction

The engine (`crank-engine`) talks to devices only through traits in `crank-devices`. Drivers are
connection factories; a connected device is a pair of channels owned by the driver's task. This keeps
the traits object-safe without `async_trait`, lets the engine actor `select!` over device events and
commands, and makes the simulator and replay transport drop-in replacements.

```rust
// crates/crank-devices/src/lib.rs (sketch)

pub enum DriverKind { FeC, Ftms, Sim }

pub trait TrainerDriver: Send + Sync + 'static {
    fn kind(&self) -> DriverKind;
    /// Connect, discover services, subscribe, apply rider config. Returns once telemetry flows.
    fn connect(&self, dev: &DeviceRef, rider: RiderConfig)
        -> BoxFuture<'static, Result<TrainerLink, DeviceError>>;
}

pub struct TrainerLink {
    pub info: DeviceInfo,                       // name, model, serial, fw (DIS / pages 80-81)
    pub caps: TrainerCaps,
    pub control: mpsc::Sender<TrainerCommand>,
    pub events: mpsc::Receiver<TrainerEvent>,
}

pub struct TrainerCaps {
    pub erg: bool, pub sim: bool, pub resistance: bool,
    pub max_resistance_n: Option<u16>,          // FE-C page 54
    pub max_target_w: u16,                      // clamp for ERG targets
}

pub enum ControlMode {
    Erg { target_w: u16 },
    Sim { grade_pct: f32, crr: f32, wind: Wind },
    Resistance { pct: f32 },                    // 0..=100
    Free,                                       // explicit flat-road SIM: grade 0, default Crr and wind (§7.9)
}
pub struct Wind { pub cw_kg_per_m: f32, pub speed_kmh: f32, pub drafting: f32 }
pub struct RiderConfig { pub rider_kg: f32, pub bike_kg: f32, pub wheel_m: f32 }

pub enum TrainerCommand { SetMode { mode: ControlMode, seq: CommandSeq }, SetRider(RiderConfig), Disconnect }
// `seq` comes from the link's shared `SeqSource` (`TrainerLink::seq`), so every sender's commands are distinct (#345)

pub enum TrainerEvent {
    Sample(TrainerSample),
    Delivered { mode: ControlMode, seq: CommandSeq }, // GATT write-with-response succeeded: bytes reached the peripheral, nothing more; confirms only the SetMode of `seq` (#345)
    Observed(TrainerObservation),               // what the trainer reports it is doing (§4.4); never "ack of command N"
    Link(LinkState),                            // Connecting | Ready | Lost (Ready = transport, rider config, caps done)
    Fault(DeviceError),
}

pub struct TrainerSample {
    pub at: MonoTime,
    pub power_w: Option<u16>,
    pub cadence_rpm: Option<u8>,
    pub speed_mps: Option<f32>,
    pub distance_m: Option<f32>,
    pub accumulated_power_w: Option<u32>,       // drop-robust averaging (§5)
    pub event_count: Option<u8>,
    pub status: TrainerStatus,                  // calibration / user-config required
    pub target_limit: TargetLimit,              // AtTarget | SpeedTooLow | SpeedTooHigh | Undetermined
}

pub struct TrainerObservation {
    pub at: MonoTime,                           // arrival time of the reply (ADR-0001 §5 tick assignment)
    pub source: ObservationSource,              // Page71Echo | Page25Flags
    pub control: Option<ObservedControl>,       // page-71 echo of the last received control page, on the grid (§4.4.1)
    pub status: Option<CommandStatus>,          // page-71 status byte: Pass | Fail | NotSupported | Rejected | Pending | Other(u8)
    pub target_limit: Option<TargetLimit>,      // page 25 flags
}

/// One echoed control page, as integers at the wire resolution (`ControlMode::grid_key`, §4.4.1).
/// A page-71 echo describes one page only: SIM is two pages (50, 51), so an echo shows half of it.
pub enum ObservedControl {
    Erg { quarter_w: u16 },                                  // page 49
    Track { grade_centi_pct: i32, crr_units: u8 },           // page 51 (Crr in 5×10⁻⁵)
    Wind { cw_centi: u8, speed_kmh: i16, drafting_centi: u8 }, // page 50
    Resistance { half_pct: u8 },                             // page 48
    NotControl(u8),                                          // e.g. page 55 was the last page received
}

pub trait HeartRateDriver: Send + Sync + 'static {
    fn connect(&self, dev: &DeviceRef) -> BoxFuture<'static, Result<HeartRateLink, DeviceError>>;
}
pub struct HeartRateLink { pub info: DeviceInfo, pub events: mpsc::Receiver<HrEvent> }
pub enum HrEvent { Sample(HrSample), Link(LinkState), Fault(DeviceError) }
pub struct HrSample { pub at: MonoTime, pub bpm: Option<u8>, pub rr_ms: SmallVec<[u16; 4]>, pub contact: Option<bool> }

pub trait Discovery: Send + Sync + 'static {
    fn scan(&self) -> BoxStream<'static, DiscoveredDevice>;   // post-filtered, classified
}

#[derive(thiserror::Error, Debug)]
pub enum DeviceError {
    AdapterUnavailable, PermissionDenied, NotFound,
    ConnectFailed(String), Gatt(String),
    Protocol { kind: ProtocolErrorKind, detail: String },  // transport-neutral; crank-ble maps crank_fec::FrameError
    Disconnected,
}
pub enum ProtocolErrorKind { Framing, Checksum, UnexpectedPage, Encode }
```

Implementations:

| Driver | Crate | Milestone |
|---|---|---|
| `FecTrainer` (FE-C over BLE) | `crank-ble` | M1 (#43) |
| `HrsHeartRate` (Heart Rate Service 0x180D) | `crank-ble` | M1 (#43) |
| `SimTrainer`, `SimHeart` (port of `shared/src/sim.ts`, seeded) | `crank-devices::sim` | M1 (#31) |
| `ReplayTrainer` (feeds a `.fecap` capture through the real FE-C driver over a fake transport) | `crank-ble` (test-only feature) | M1 (#42) |
| `FtmsTrainer` | `crank-ble` | M3 (#45) |

Mode semantics are the engine's, not the driver's: the engine decides *what* the trainer should do
(target watts, grade); a driver only encodes it. ERG policy (§7) therefore works the same for FE-C,
FTMS and the simulator.

## 4. Decision: FE-C over BLE codec (`crank-fec`)

### 4.1 Sources

- **Tacx, "FE-C over BLE — Simple how-to for engineers", v1.0.0** (D. de Nijs, effective 20-8-2015; title
  page dated 17/02/2015). Tacx does not publish it; a community copy is in
  https://github.com/abellono/tacx-ios-bluetooth-example (`How-to FE-C over BLE v1_0_0.pdf`), read for this
  ADR. Garmin lists Tacx trainer documentation as "available by request"
  (https://developer.garmin.com/tacx-trainer/); asking for a current revision is a pre-step of #44.
- **ANT+ Device Profile — Fitness Equipment** (thisisant.com) defines the page contents. It needs an ANT+
  adopter login and was **not retrieved**. Page layouts below are from the profile as implemented by
  pycycling (`pycycling/tacx_trainer_control.py`, https://github.com/zacharyedwardbull/pycycling, tested by
  its authors against a NEO) for pages 16, 25, 48–51, 55, 70, 71; pages 54, 80, 81 are not cross-checked
  and are logged raw during HIL (#44).

What the Tacx document states:

1. The transport is the Nordic UART Service with Tacx UUIDs: `6E40FEC1-…` service, `…FEC2` notifies
   trainer → app, the other characteristic receives app → trainer. (The document labels both characteristics
   `FEC2`, an evident typo; the probe and pycycling both write to `…fec3`.)
2. Writes carry 1–20 bytes; an FE-C message fits in one write, no fragmentation.
3. **Recommended rate is 4 Hz in both directions**, "the native rate over ANT".
4. Each write/notification is one complete ANT message: `A4 | len | type | channel | 8-byte page | checksum`.
   `len` = data length + 1 (= 9). Channel is 5 from the trainer and is ignored on writes.
5. Checksum: the prose says "the sum of all bytes excluding the 0xA4 sync byte", but the document's own
   worked example `A4 09 4E 05 10 19 04 00 00 00 FF 24 → 30` matches **XOR over all bytes including
   sync** (`0x30`), not the sum excluding sync (`0xAC`) nor XOR excluding sync (`0x94`) (computed for this
   ADR). XOR including sync is also the standard ANT message checksum. pycycling sends the arithmetic sum,
   so the NEO may not check the checksum on writes at all.

**Decision:** encode with XOR over all bytes including sync; decode verifies it and rejects mismatching
frames as `FrameError::Checksum` (counted in a metric and logged, never passed on). HIL check 1 (#44)
confirms the NEO accepts XOR-checksummed writes. Writes use message type **`0x4F` (acknowledged data)**,
as pycycling does against a NEO; HIL check 2 confirms.

**HIL result (#44 Part A, 2026-10-14, `docs/hil/2026-10-14-fec.md`).** The NEO answered a page-70 request
under all four checksum rules, including a deliberately wrong one: it **does not verify the checksum on
writes** (11 of 12 requests were answered; the one lost reply is the §4.4 effect, not a rejection). It also accepted
message type `0x4E` as well as `0x4F`, with and without GATT response; every effect check (page 49 followed by
the page-71 echo) matched. The decisions above stand: the NEO's own frames always carry XOR including sync,
and that is what crank sends and verifies. Nothing about the NEO's tolerance is relied on.

### 4.2 Pages

From trainer (decoded):

| Page | Name | Fields (byte: meaning, unit) |
|---|---|---|
| 16 `0x10` | General FE data | 1: equipment type (25 = trainer); 2: elapsed time, 0.25 s, rolls over at 64 s; 3: distance, m, rolls over at 256; 4–5: speed, 0.001 m/s; 6: HR (0xFF = none); 7 hi nibble: FE state (ready / in use / finished) |
| 25 `0x19` | Specific trainer data | 1: update event count; 2: cadence, rpm (0xFF = none); 3–4: accumulated power, 1 W, rolls over at 65 536; 5 + 6 lo nibble: instantaneous power, 12 bit, 1 W (0xFFF = none); 6 hi nibble: trainer status (power calibration / resistance calibration / user configuration required); 7 lo bits: target power limits (0 at target, 1 speed too low, 2 speed too high, 3 undetermined); 7 hi nibble: FE state |
| 54 `0x36` | FE capabilities (on request) | 5–6: maximum resistance, N; 7: supported modes (basic resistance, target power, simulation) |
| 71 `0x47` | Command status (on request) | 1: last command page; 2: sequence; 3: status (0 pass, 1 fail, 2 not supported, 3 rejected, 4 pending); 4–7: echo of command data |
| 80 `0x50`, 81 `0x51` | Manufacturer / product info | hardware revision, manufacturer id, model; software revision, serial |

To trainer (encoded):

| Page | Name | Fields |
|---|---|---|
| 48 `0x30` | Basic resistance | 7: total resistance, 0.5 % units (0–200) |
| 49 `0x31` | Target power (ERG) | 6–7: target, **0.25 W** units, little-endian |
| 50 `0x32` | Wind resistance | 5: wind resistance coefficient, 0.01 kg/m; 6: wind speed, km/h + 127; 7: drafting factor, 0.01 |
| 51 `0x33` | Track resistance (SIM) | 5–6: grade, **0.01 %, offset −200.00 %** (`0x4E20` = 0 %); 7: rolling resistance coefficient, 5×10⁻⁵ |
| 55 `0x37` | User configuration | 1–2: rider mass, 0.01 kg; 4–5: bike mass, 0.05 kg (12 bit) + wheel diameter offset; 6: wheel diameter, 0.01 m; 7: gear ratio, 0.03 |
| 70 `0x46` | Request data page | 1–2: `0xFFFF`; 3–4: `0xFF`; 5: transmission count, bit 7 = reply acknowledged; 6: requested page; 7: `0x01` (data page) |

Unused bytes are `0xFF`. Unknown pages decode to `Page::Unknown { page, raw }` and are logged at debug.

**Tentative pending HIL #44** (the ANT+ FE profile was not retrievable, §4.1; the items below are codec
policy, either raw values kept without meaning or a mask or validity rule, no semantics invented). Part A
results (2026-10-14, NEO fw 0.7.4) are marked; the rest stays tentative:

- Page 16: `equipment_type` is masked with `0x1F` (bits 5–7 reserved). **Part A:** bits 5–7 were 0 in all
  456 captured page-16 frames (type `0x19`), so the mask never mattered on this NEO; it stays tentative
  because zero bits do not prove the bits are reserved.
- Page 54: `max_resistance_n` is the raw `u16`; whether `0xFFFF` means unavailable is undecided and left to
  the consumer (`crank-ble` currently maps it to `None`, covered by the driver test
  `page_54_max_resistance_0xffff_is_unavailable_and_other_values_are_kept`). **Part A:** the NEO reports `200` N and modes
  `0x07` (basic resistance, target power, simulation) in every reply; `0xFFFF` was never seen. Whether
  `0xFFFF` means unavailable stays tentative.
- Page 55: wheel offset nibble 0–9 is millimetres and `0xF` means no offset; 10–14 decode to `None` pending
  confirmation that 10 is not valid. **Part A:** the NEO accepts the corrected layout (708 mm sent as byte 6 =
  70, nibble 8; read back byte for byte), and stores and reports nibbles 10, 12 and 14 verbatim; it reports a
  sent `0xF` as `0`. The NEO therefore gives no evidence either way about 10–14, and the decode to `None`
  stays a codec policy, tentative.
- Page 70: a count of 0 encodes `0x80` and decodes to `times: 0, acknowledged: true`. **Part A (n = 1 trial
  per count):** `times` = 1 gave one reply, 3 gave three, and 0 gave five replies within 0.82 s of the
  request (an immediate pair, then one per ~0.24 s) and then none within the 4 s window. So the NEO
  repeats a count-0 request a bounded number of times (five in the one trial), which fits "until
  acknowledged" with a cap; the cap itself is one observation and stays tentative.
- Requests for a page the NEO does not serve as data (16 and 25, one trial each). **Part A:** it answers
  with page 71 whose last-page byte is the *requested* page (`0x10`, `0x19`) and status `2` (not
  supported): `47 10 DD 02 FF FF FF FF`. An unsupported request therefore overwrites page 71's
  last-page field, so the next poll no longer echoes the last control page (it reads `NotControl`, see
  rule R1 in §4.4.1, engine routing tracked in #226). Whether a *supported* request (54, 80, 81, 55) also overwrites it is not
  established by Part A (no request-then-poll capture); crank sends only 54 (at connect, before any
  poll) and 71.
- Pages 48/50 endpoints. **Part A (settled):** 100 % (`200`) and page 50 at 1.86 / +127 km/h / 1.0 are
  applied as numbers (echo `C8` and `BA FE 64`).
- Pages 49 and 51 endpoints. **Part A (settled, contradicts the earlier "numeric, not sentinels"):** the
  NEO treats page 49 `0xFFFF` and page 51 Crr `0xFF` as invalid. The echo of `0xFFFF` reads `0x0000` (the
  previous target is replaced by 0 W); the echo of Crr `0xFF` keeps the previous Crr. **Confirmed by HIL
  Part A** (`docs/hil/2026-10-14-fec.md`, check 3, "Endpoints"): `encode` rejects both with
  `EncodeError` (`Field::Watts`, `Field::Crr`), judged on the wire value after rounding, so the largest valid
  values are 16383.5 W (`0xFFFE`) and Crr 0.0127 (`0xFE`) (#215; these two are inferred from the sentinels,
  not measured: Part A sent only `0xFFFF` and `0xFF`).
- Page 49 resolution. **Part A:** the NEO quantises the target to whole watts: 200.25 W is echoed as 200 W
  and 200.5 W as 201 W, so §7.1's 1 W grid is the real resolution and 0.25 W is wire format only.
- Pages 54/80/81 layout. **Part A (settled):** page 80 reads hardware revision 1, manufacturer 89
  (`0x59`, Tacx), model 2800 (`0x0AF0`); page 81 reads supplemental revision 0, main software revision 7 (DIS
  firmware reads 0.7.4) and a serial; all as the codec decodes them.

### 4.3 Codec API

```rust
// crates/crank-fec/src/lib.rs (sketch) — no I/O, no async, no allocation
pub enum MsgType { Broadcast = 0x4E, Acknowledged = 0x4F }
pub struct AntFrame { pub msg_type: MsgType, pub channel: u8, pub page: Page }

pub enum Page {
    GeneralFe(GeneralFe), Trainer(TrainerData),
    BasicResistance { pct: Option<f32> }, TargetPower { watts: f32 },
    Wind { cw_kg_per_m: Option<f32>, speed_kmh: Option<f32>, drafting: Option<f32> },
    Track { grade_pct: Option<f32>, crr: f32 },
    Capabilities(FeCapabilities),
    UserConfig { rider_kg: Option<f32>, bike_kg: Option<f32>, wheel_m: Option<f32>, gear_ratio: Option<f32> },
    Request { page: u8, times: u8, acknowledged: bool, command_type: u8 },
    CommandStatus(CommandStatus), Manufacturer(ManufacturerInfo), Product(ProductInfo),
    Unknown { page: u8, raw: [u8; 8] },     // all eight page bytes verbatim
}
// Control pages round-trip through decode, so the control variants above are also decoded.
pub enum ControlPage {
    BasicResistance { pct: f32 }, TargetPower { watts: f32 },
    Wind { cw_kg_per_m: f32, speed_kmh: f32, drafting: f32 },
    Track { grade_pct: f32, crr: f32 },
    UserConfig { rider_kg: f32, bike_kg: f32, wheel_m: f32 },
    Request { page: u8, times: u8 },
}
#[non_exhaustive] pub enum Field { Pct, Watts, CwKgPerM, SpeedKmh, Drafting, GradePct, Crr, RiderKg, BikeKg, WheelM, Times }
pub struct EncodeError { pub field: Field }
pub fn encode(p: &ControlPage) -> Result<[u8; 13], EncodeError>;   // range-checked, never clamps silently
pub fn decode(b: &[u8]) -> Result<AntFrame, FrameError>;           // Sync | Length | Checksum | Truncated
```

Values that do not fit a page field (target at or above 16 383.625 W (rounds to `0xFFFF`), grade outside ±200 %, Crr at or above 0.012725 (rounds to `0xFF`),
negative masses) are `EncodeError`s; clamping to trainer capabilities is the engine's explicit job (§7).
`crank-devices` rejects SIM's Crr above `CRR_MAX` = 0.0127 (unit `0xFE`) at the mode boundary (`ControlMode::grid_key`),
so the same typed error surfaces there and not late from the BLE writer (#237).

### 4.4 Command pacing and acknowledgement

- **One writer task per connection**, ticking at **4 Hz** (Tacx's rate). It holds coalescing slots,
  not a queue: `control` (latest `ControlMode`), `rider` (page 55), `requests` (FIFO of page-70 requests).
  Per tick it writes at most one message, priority reserved page-71 poll (subject to the SIM-pair exception below) > `control` > `rider` > other `requests`. A newer target
  replaces an unsent older one, so the trainer always gets the latest target and nothing piles up.

**Amendment (#43): reserved poll tick (2026-10-13).** A page-71 request due on the nominal
1 s grid reserves the next writer tick, even with single-page control pending; it cannot occupy two
consecutive ticks or defer the same pending value twice. This prevents observation starvation while
keeping single-page control latency within two ticks. A pending SIM pair (50 then 51) instead runs on
two consecutive ticks before the poll; that poll may be late by two ticks, with no change to nominal
due times. Steady SIM alternates keep-alive pages one second apart, polling on the following tick.
For continuously superseded SIM pairs, finish the current pair then service an overdue poll before
starting another pair. An in-flight pair finishes its track page with the newest value before a
coalesced wind update, so a superseding SIM update can be delivered track then wind. A poll already
deferred by one SIM pair takes the next tick even if a newer pair is pending; polls are never more
than two ticks late against the nominal grid and never occupy consecutive ticks. Both SIM pages are
written within two ticks of the desired change, except when the pair's first free tick goes to such
an already-deferred poll: then completion is within three ticks (0.75 s), never more. ERG, resistance,
and single-page control remain within two ticks. This bounds observation starvation, which affects
safety-relevant trainer_following. The extra SIM tick arises under back-to-back changes faster than
real terrain; the writer's share of `L` is 0.5 s nominal. #44 check 3 measured the age of stale echoes
including slot/coalescing delay (§4.4.1: at most about 0.8 s against `L` = 2 s).
Latency is measured per page from the moment it first becomes pending; coalescing replaces the value, not the deadline.
Rider configuration is written on connection; explicit SetRider on a live connection returns a
protocol fault and requires a new connection. Reserving polls avoids five-second observation expiry;
one tick of single-page delay remains inside the control latency budget.

- `ControlMode::Sim` needs two pages (50 then 51). When both change they go out on consecutive ticks.
- **Keep-alive:** the current control page is re-sent every 2 s even if unchanged. In SIM, pages 50 and 51
  alternate 1 s apart, each followed by the page-71 request (the SIM echo schedule, §4.4.1). Writes are idempotent;
  HIL check 7 measures whether the NEO needs it.
- **Transport acknowledgement:** writes use GATT write-with-response; a GATT error becomes
  `TrainerEvent::Fault(DeviceError::Gatt)`. One write in flight at a time.
- **No command-specific confirmation.** FE-C over BLE gives no verifiable way to tie a reply to one
  command: page 71 reports the last received control page (byte 1), a sequence byte (byte 2) whose
  semantics are defined in the unretrieved ANT+ profile, a status (byte 3) and an echo of that command's
  data (bytes 4–7) (layout as implemented by pycycling), and there is no verified bound on how late a reply
  may arrive. Tags in the data bytes wrap and cannot identify a delayed reply either. crank therefore keeps
  two separate, honest signals:
  - **Delivery (transport):** every write uses GATT write-with-response. Success →
    `TrainerEvent::Delivered { mode, seq }`, meaning the bytes of the `SetMode` of sequence `seq` reached the
    peripheral and nothing more (a mode replaced before its last page is never confirmed); a GATT
    error → `Fault(DeviceError::Gatt)`.
  - **Observation (trainer state):** while a controlled mode (ERG, SIM, resistance, `Free`) is active the
    writer requests page 71 every `T_poll` = 1 s through the `requests` slot (fixed cadence, aligned in SIM
    to the page alternation of §4.4.1; no extra request after a mode change, because no single reply
    decides anything). Each reply becomes
    `TrainerEvent::Observed` with the echoed control page as an `ObservedControl` on the wire grid, the status
    byte as reported, and its arrival time. Page 25's target-limit flags are observations too. An
    observation says "the trainer reported state X when this reply arrived", never "command N was applied",
    and nothing bounds how old the reported state is.
- **How the engine uses observations:** the trainer-following state machine of §4.4.1
  (`crank-engine::erg::following`). It turns the stream of observations into *verified following*, never
  into a claim from one reply. The engine never retries a write because of an observation; the 2 s
  keep-alive is unchanged.
- Pages 48, 50 and 55 are observed through the page-71 echo when they were the last control page, and
  otherwise through page 25 behaviour and page 54.
- **Hardware gate (#44, check 3):** does the NEO answer page 70 → page 71, and does it echo bytes 4–7 of
  pages 49 and 51? If not, `Observed` comes only from page 25 flags, `trainer_following` is permanently
  `unknown` (the target-limit flags are still shown, §7.6), and the ADR is amended before #43 implements the
  step. The same check measures page-71 reply latency (request written → reply arrived) and the end-to-end
  latency from a desired change to the first reply echoing it, which calibrate the constants of §4.4.1. **Enhancement, gated on
  #44:** if the check shows that the sequence byte increments verifiably per received control page,
  command-specific correlation may be added later as a new ADR amendment; v1 does not depend on it.
  **Result (#44 Part A, 2026-10-14):**
  - *Gate passes.* The NEO answers page 70 → page 71 (request-to-reply p50 0.06 s) and echoes bytes 4–7 of
    pages 48, 49, 50 and 51 exactly, with status `0` (pass) and the last control page in byte 1. Page 55 is
    **not** echoed: after a page-55 write byte 1 still names the previous control page. Before any control
    page, byte 1 is `0x30` and the echo is `FF FF FF 00`, which is a valid resistance echo of 0 %. Callers
    must therefore not treat that echo as a trainer-following disagreement.
  - *Sequence byte.* It increments by 1 for each control page (48–51) and for each page-70 request the
    NEO receives (not for page 55), wrapping at 256. It does increment verifiably, so the gated enhancement
    is feasible later (a reply whose sequence is exactly 1 above that of a request/control pair proves no
    other message intervened); v1 stays as decided.
  - *Lost replies.* A page-70 request for page 71 is sometimes never answered, with the sequence byte
    showing it was received. Counted by sequence number over the Part A captures
    (`frames::reply_accounting`, offline test with duplicates and gaps): 5 of 79 requests sent in a row
    (250/500/1000/2000 ms apart), 4 of 40 requests 0.1–1 s after a control write, and 27 of 344 (7.8 %) of
    the driver's own 1 s polls; 0 of 12 in check 2 and 3 of 32 in check 3. The loss does not depend on
    spacing (2/19 at 250 ms, 0/19 at 500 ms, 3/19 at 1000 ms, 0/22 at 2000 ms) or envelope (§4.1). A
    reply that does arrive does so within 0.12 s (n = 317); a lost one is not answered later. The next
    poll is the recovery, which is already the design (never one reply). In SIM it costs one reply period
    (2 s) for the affected component.
  - *Repeated replies.* Of 397 page-71 frames in the driver run, 80 are `0x4E` (broadcast) copies of a
    `0x4F` reply with the same sequence and bytes: 66 within 1 ms of the original, the rest up to one
    4 Hz slot (0.24 s) later. Replies are not always `0x4F`. The driver turns every frame into its own
    `Observed` event ("one reply, one observation", no deduplication). That is harmless to
    §4.4.1: a copy carries the same value and sequence, so it can never disagree with its original, and
    `T_verify` requires the agreeing replies of a verification to be spread over at least 2 s, so a burst
    of copies cannot verify a component. A copy does count toward `N_follow`, so a verification may rest
    on two distinct replies at least 2 s apart plus a copy; the sequence byte would allow deduplicating
    copies exactly, which is the same gated enhancement as above.
- **Connect sequence:** connect → discover → subscribe `fec2` → read DIS → page 55 (rider config) →
  request page 54 (capabilities) → `TrainerLink` returned with `Link(Ready)` → engine sets the mode. The
  driver never chooses a control mode itself; restoring control is always the engine's `SetMode`.
  (Amendment #801, §6.1.1, implemented by #805: an observe step, at most three page-70 requests for page 71 and the
  page 25s that arrive, goes before page 55, and its `ConnectEcho` is emitted just before `Link(Ready)`.)

**Amendment (#610): phase-locked page-71 request. Status: proposed, pending the `hil_fec phase`
sweep.** Production still runs the free 1 s `T_poll` grid above. PR 2 of #610 implements this once
the owner's sweep has fixed `D`.

*Evidence (NEO 55624, firmware 0.7.4).* The NEO stops broadcasting page 16 (speed, distance) for
22–25 s at a time when the page-71 request keeps one relation to the page-16 slot. In
`docs/hil/captures/latency.fecap` (#44 Part A, crank's own writer, 1 Hz polls, 348 s):

- **Matched rates.** The NEO's broadcast frames sit on a 250.015 ms grid, four frames per
  1000.06 ms. That equals the poll period (1000.08 ms, 344 polls). So the request keeps its place
  among the trainer's frames (always about 0.8–0.88 of a frame slot); what moves is page 16's slot.
- **Plateaus.** Page 16's slot moves relative to the request in steps of one frame slot. Between
  steps the request sits 12–24 s on one offset after page 16 (plateaus near 470, 980, 720, 500 and
  200 ms).
- **Outages.** After 21–24 s on the plateau near 200 ms (one slot after page 16), page 16 stopped
  entirely: 25.23 s from 108.6 s (ERG) and 22.23 s from 240.6 s (SIM). The NEO kept sending at its
  normal rate and put page 25 in the slots page 16 was due in. Page 16 came back at a new slot.
  Inside the outages the request's offset, extrapolated from the last page-16 slot, ran from
  192–193 ms to 393–424 ms.
- **Thinning.** Near 940 ms (the request just before page 16), page 16 thins out to about one per
  2 s: the reply takes its slot.
- **The owner's ride (#610, 2026-11-08).** Speed was blank for 21–22 s every 131–133 s; here the two
  outages start 132.0 s apart. The `speed` hold of 6 s (ADR-0001 §5, #437) is not meant to bridge an
  outage; widening it would hide one, not follow a slower page.
- **Without polls** (`idle.fecap`), page 16 is every fifth frame (gaps of 1.23–1.26 s) and there are
  no outages.

Binned by offset (requests followed by page 16 within 1.5 s; `hil_fec/phase.rs`, whose tests assert
these values on the capture):

- 250–400 ms: 0–18 % followed. Unsafe.
- 900–950 ms: 36 %. Unsafe.
- 650–750 ms: ≥ 90 %. Safe.
- The other offsets are mixed or were never visited.

*Decision (proposed).*

- **Lock.** While page 16 arrives, the page-71 request is due at `last16 + D + n·T_poll`: the first
  such instant (n ≥ 0) at least `T_poll`/2 after the previous request. `last16` is the arrival of
  the last page 16; `T_poll` = 1 s. This is `hil_fec`'s `PhaseLock`, so the sweep measures this
  request timing. It writes nothing else: no SIM keep-alive or control page is interleaved, so the
  sweep does not test the SIM alignment below. PR 2's acceptance ride does.
- **`D` is TBD by the sweep.** It will be the centre of the widest safe band, which must be
  ≥ 150 ms wide: 75 ms to either edge against the ~30 ms BLE connection-interval quantisation.
- **Provisional band from the capture:** 650–750 ms safe. Avoid 150–450 ms and 900–1000 ms.
- **Absent page 16.** The same formula with the last page 16 seen gives one request per `T_poll`,
  still `D` after the last known slot. A missing page 16 therefore never moves the request into the
  band relative to where page 16 was. Before a connection's first page 16 (the connect sequence),
  the free 1 s grid applies; page 16 arrives within about 1.25 s.
- **Writing the request.** It is written at its due instant, not on the next 4 Hz writer tick. A
  tick-quantised poll would need a safe band ≥ 250 ms plus jitter. One write stays in flight at a
  time: a poll due while a control write is in flight goes out when that write completes. The
  reserved-poll-tick amendment above becomes "a poll is never more than one write late against its
  due time". Control pages keep the 4 Hz tick grid and lose no tick to a poll.
- **SIM alignment.** Today each SIM keep-alive page (50, 51; alternating, each every 2 s) is followed
  by the poll on the next free tick. Under the lock the poll's time is set by page 16, so the
  alternating keep-alive page moves instead: it is written on the last writer tick before the poll's
  due time. Each SIM component still gets a reply every 2 s (`P_c` unchanged), and ERG and
  resistance every 1 s. A changed SIM page is still written at once, as before.
- **Reply timeouts (§4.4.1).** `T_poll` stays 1 s on average, so `P_c`, `T_unknown(c)` = `4·P_c` +
  1 s and the per-hour silent rates keep their form. A step of page 16's slot stretches one reply
  interval, by up to `T_poll`/2 plus one slot under the half-period rule. PR 2 measures the
  reply-interval distribution under the lock from the sweep capture and re-derives the silent rates
  of the `T_unknown` row from it before this amendment is accepted. If they exceed the rates stated
  there, `T_unknown` changes in the same PR.
- **Acceptance.** A `hil_fec phase` PASS (runbook `docs/hil/phase.md`) sets `D`; only a complete
  sweep has a verdict (a link drop or a partial capture is INCOMPLETE). Then a ride captured with
  `CRANK_CAPTURE_DIR` under PR 2, in ERG and in SIM (which verifies the SIM alignment with control
  and keep-alive writes interleaved), must show no page-16 gap over 2.5 s: `hil_fec analyse` gives
  `page16_phase.page16_gaps_over_2_5_s` empty (`max_page16_gap_ms` ≤ 2500). `outages` lists only
  gaps of 6 s or more and does not decide acceptance.
- **Firmware.** This is NEO fw 0.7.4 behaviour. Another firmware or trainer may rotate its pages
  differently; the lock only assumes that the trainer broadcasts page 16 periodically.

#### 4.4.1 Trainer-following state machine (amendment, #54)

**Why it was restructured.** The first rule (round 3 of the #46 pre-mortem) had two defects found by the
astra pre-mortem. The mismatch grace restarted on every 1 Hz ramp update, and one stale agreeing reply
flipped the state. Its fixes in rounds 1–2 of #54 kept one aggregate machine with per-component clauses
added in prose, and the review kept finding interactions between them:

- grace renewed by transition storms;
- stale SIM components blocking each other's recovery;
- lagging replies bypassing the missing-component check;
- a verification deadline that assumed quiet segments.

The design is therefore split in two:

- **one small machine per commanded component**, with its own evidence, expiry and verdict;
- an **aggregate verdict that is a pure function** of the component verdicts and holds no memory of its own.

The transition tables below are implemented literally by an executable model,
`docs/adr/models/trainer_following.py` (Python, stdlib only). The model explores the discretised state
space exhaustively and replays every pre-mortem counterexample as a named scenario. The `following-model`
flake check runs it in CI. The Rust implementation (`crank-engine::erg::following`, #32) must agree with
it.

**What it can and cannot claim.** A reply's content cannot show how old it is (§4.4). The machine therefore
never decides on one reply.

- A component is `following` after at least 3 consecutive agreeing replies about it, spread over at least
  2 s.
- It is `not_following` after a disagreement that has lasted at least 2 s, confirmed by a second
  disagreeing reply, with no verification in between.
- The aggregate is `following` only when every component of the desired mode is.

Stale replies are not detected. A trainer that keeps sending stale agreeing replies for 2 s or more is
reported `following`. Only a verified sequence byte (§4.4 enhancement, gated on #44) could close this gap,
and v1 claims nothing beyond these definitions.

**Components and grid.**

- Values are compared as integers at the wire resolution, never as floats. `ControlMode::grid_key()` in
  `crank-devices` gives ERG in 0.25 W, grade in signed 0.01 % (without page 51’s offset), Crr in 5×10⁻⁵, resistance in
  0.5 %, and wind in 0.01 kg/m, 1 km/h and 0.01.
- The engine emits desired modes already on that grid. §7.1 rounds ERG to 1 W, which is exact in 0.25 W.
  Grade, Crr, resistance and wind are rounded to the grid where the engine produces them.
- A desired mode has one **component** per control page that carries it:

  | Desired mode | Components (page) | Reply period `P_c` |
  |---|---|---|
  | ERG | `erg` (49) | 1 s |
  | resistance | `resistance` (48) | 1 s |
  | SIM and `Free` (flat-road SIM, §7.9) | `track` (51: grade + Crr), `wind` (50) | 2 s each |

- A page-71 echo describes one page, so it is a reply about exactly one component.

**SIM echo schedule (driver, §4.4).** In SIM the writer alternates the keep-alive pages: page 50 and page 51,
each every 2 s and 1 s apart. The 1 s page-71 request follows each of these writes on the next free tick.
Each SIM component therefore gets a reply every 2 s. A changed SIM page is still written at once (on
consecutive ticks if both changed), and the alternation continues from there.

**Activity.** The machine is *active* exactly while two things hold:

- the trainer link is `Ready`;
- the engine has a current desired `ControlMode` (`Some`).

`Activate` fires whenever both start to hold, whatever the cause: first connect, reconnect (§6), the start of
a ride on a connection that stayed open, or control resuming after "Release trainer". `Deactivate` fires the
moment either stops holding, and clears every component. A second ride on the same connection therefore
activates exactly like the first.

**Desired history.** For each component the engine keeps the values it desired in the last `L`, with the
instant each stopped being desired. A changed desired mode updates that history and runs C8/C9 for
components that stop or start being required. **Desired-state changes are not otherwise an input to any
machine.** Transitions and continuous updates are treated identically: lag acceptance runs from when a value
stopped being desired, never from a transition, so neither a storm of transitions nor a ramp can defer or
renew anything.

**Constants.**

| Constant | Value | Source |
|---|---|---|
| `T_poll` page-71 request period | 1 s | §4.4. Gives `P_c` above (SIM: alternation) |
| `L` lag acceptance: how long after a value stopped being desired an echo of it still agrees | 2 s | Bounds the age of a **stale echo**: an echo of a value that has been superseded by a newer desired value. Budget: the writer delay (≤ 2 ticks (0.5 s) nominal; ≤ 3 ticks (0.75 s) worst case for a SIM pair behind a deferred poll, §4.4) during which polls still read the old value, plus reply latency (≤ 0.12 s). **HIL calibration (#44 check 3, Part A, 2026-10-14, `docs/hil/2026-10-14-fec.md`)**: in the driver run (60 ERG and 30 SIM changes, 397 page-71 frames, about 6 min) 2 echoes were stale after the new value was written, 16 ms and 22 ms after the write (both ERG; none in SIM track), so the age from the desired change is at most 0.75 s + 0.022 s ≈ 0.8 s. `L` = 2 s keeps 1.2 s of margin. (The first-echo latency of a new value, ERG ≤ 2.2 s and SIM ≤ 4.3 s, is **not** what `L` bounds; it is checked against `T_unknown(c)` below.) Reproduce: `hil_fec analyse` |
| `N_follow` agreeing replies to verify a component | 3 | Design: a single or duplicated reply never decides |
| `T_verify` minimum span of those replies | 2 s | Design: a burst of delayed replies arriving together never verifies |
| `T_mismatch` minimum span of a disagreement episode before `not_following` | 2 s | The previous 2 s rule (8 ticks) |
| `T_unknown(c)` silence: required time without a reply about component c | `4·P_c + 1 s` = 5 s (ERG, resistance), 9 s (SIM components) | **Per component (HIL #44 Part A).** A reply gap is `(m + 1)·P_c` after `m` consecutive lost replies; c is `silent` (C7) once the gap reaches `T_unknown(c)`, so `m` = ⌈`T_unknown(c)` / `P_c`⌉ − 1 losses in a row make a healthy component silent and then `not_following` (A3). The NEO never answered 27 of 344 polls (p = 7.8 %, `latency.analysis.json`; check 2: 0 of 12, check 3: 3 of 32 = 9.4 %, spacing: 5 of 79 = 6.3 % in a row and 4 of 40 = 10 % just after a control write). With independent losses a component slot of period `P_c` starts such a run at rate `p^m` per slot, i.e. `3600 / P_c · p^m` per hour. **Flat 5 s:** ERG `m` = 4, 0.14 per hour; one SIM component `m` = 2 (gap 6 s), `p²·1800` = 11 per hour, and a SIM ride has two (track, wind), so 22 per hour: unacceptable. **4·P_c + 1 s:** ERG `m` = 4 (gap 5 s), 0.14 per hour; one SIM component `m` = 4 (gap 10 s; three losses give 8 s and are tolerated), 0.068 per hour, 0.14 per hour per ride. At the highest rate measured after a control write (4 of 40 = 10 %) the new rule gives 0.36 per hour (ERG, or SIM per ride), at the in-a-row rate (5 of 79 = 6.3 %) 0.06. Measured, no component ever exceeded 4.05 s (SIM) or 2.04 s (ERG), and the largest first echo of a changed value was 4.21 s (SIM track) and 2.19 s (ERG). **Independence is assumed, not shown:** the 27 losses of the latency capture were all isolated (no two requests in a row), where independence expects 2.1 adjacent pairs (probability of none 0.12); the spacing capture (`spacing.analysis.json`, 9 of 120 lost) has one adjacent pair (observed 1, expected 0.67); and in the SIM phase no two replies of the same component were lost in a row (135 requests, 0.82 expected, probability of none 0.44). The data neither support nor contradict a burst-free loss process, so Part B counts `silent` episodes on a healthy NEO over a long SIM ride; the rule changes only if they exceed the rate above |
| `T_decide(c)` decision deadline (derived, not tuned) | `T_verify + T_mismatch + 3·P_c` = 7 s (ERG, resistance), 10 s (SIM components) | Checked by the model's fair walk |

A change to `L`, `T_unknown(c)` or the reply periods is an ADR amendment backed by #44 numbers. The model's
constants must be changed in the same commit; the model fails when its constants differ from this table
(`check_constants`).

**Reply routing.** A reply (`TrainerEvent::Observed`) arrives at `t` = `at`. It is routed by the first
matching rule:

| # | Reply | Effect |
|---|---|---|
| R1 | Any of: page-25 flags; `control = None` or `NotControl` (e.g. page 55 or an unsupported request was the last page received; it says nothing about any component), **whatever the status** (an unsupported request gives `NotControl` with status `NotSupported`, #44 Part A); status `Pending` or `Other` | Neutral: no effect on anything |
| R2 | About a required component c: status `Pass` and the echo equals c's current desired value, or a value c had at some instant in `[t − L, t]` | **Agree** for c |
| R3 | About a required component c: anything else (other value; status `Fail`, `NotSupported` or `Rejected`, even with an equal echo) | **Disagree** for c |
| R4 | About a component that is not required but was required at some instant in `[t − L, t]` | Neutral: the trainer still reports the previous mode |
| R5 | About a component that was not required at any instant in `[t − L, t]` | **Disagree** for every required component. The trainer reports a control page crank is not sending |

`TrainerEvent::Delivered` and `Fault(Gatt)` are not inputs. Delivery says nothing about what the trainer
does (§4.4).

**Component machine.** Each component c has:

- a state ∈ {`unverified`, `following`, `not_following`, `silent`};
- `streak`: the consecutive Agree replies since the last Disagree, as a count and the arrival time of the
  first;
- `dis_since`: the start of the open disagreement episode, or none;
- `last_evidence`: the arrival of the last Agree/Disagree, or the start, counted in required time;
- `not_required_since`: none while c is required.

Each Agree or Disagree for c is evaluated in row order:

1. **C2 is a pre-step.** If its guard holds it applies, and evaluation continues.
2. Then **the first matching row among C3–C6** for the reply's class wins.

Valid evidence for c is recorded whatever the other components are doing. The model evaluates exactly this
order: it walks `REPLY_ROWS` in sequence, and `check_table_order` fails CI if the row order of this table
and the model's ever diverge.

| # | When | Guard | Next state | Actions |
|---|---|---|---|---|
| C1 | c starts: `Activate`, or required again after more than `T_unknown(c)` not required | none | `unverified` | `streak` = empty, `dis_since` = none, `last_evidence` = now |
| C2 | **pre-step** for any Agree/Disagree: c is `silent`, or `t − last_evidence ≥ T_unknown(c)` (evidence too old even if C7 has not run, e.g. c stopped being required at that instant) | none | `unverified`, then continue with C3–C6 | `streak` = empty, `dis_since` = none |
| C3 | Agree | after adding it, `streak` has ≥ `N_follow` replies and `t − streak.first ≥ T_verify` | `following` | add to `streak`, `last_evidence` = t, `dis_since` = none |
| C4 | Agree | otherwise | unchanged | add to `streak` (first = t if it was empty), `last_evidence` = t |
| C5 | Disagree | `t − (dis_since or t) ≥ T_mismatch` | `not_following` | `streak` = empty, `last_evidence` = t, `dis_since` = `dis_since` or t |
| C6 | Disagree | otherwise | `following` → `unverified`; others unchanged | as C5 |
| C7 | tick, c required and not `silent` | `now − last_evidence ≥ T_unknown(c)` | `silent` | `streak` = empty, `dis_since` = none |
| C8 | c stops being required | none | `following` → `unverified`; others unchanged | `streak` = empty, `not_required_since` = now. `dis_since` and `not_following` are **kept** |
| C9 | c required again within `T_unknown(c)` | none | unchanged | `last_evidence` += now − `not_required_since` (silence counts required time only), `not_required_since` = none |

Properties of this table:

- Verification never carries over to a new requirement (C8).
- A disagreement episode survives short mode toggles (C8/C9).
- Only C3 ends an episode (or C1, C2 and C7 reset it). No transition can.

**Aggregate verdict.** The engine maps the required components' states to `TrainerFollowing`, a field of
`RideStatus`. The mapping is a pure function with no memory of its own:

| # | Condition (first match) | `TrainerFollowing` (serde) | UI | Compliance (§7.8) |
|---|---|---|---|---|
| A1 | machine inactive | `unknown` | no claim | counted |
| A2 | every required component `silent` | `unknown` | no claim | counted |
| A3 | any required component `not_following` or `silent` | `not_following` | "Trainer is not following the target", naming the component (e.g. "grade not confirmed") | **excluded** |
| A4 | every required component `following` | `following` | none needed (normal state) | counted |
| A5 | any required component with an open episode (`dis_since` ≠ none) | `suspect` | no claim | **excluded** |
| A6 | otherwise | `checking` | no claim | counted |

`RideStatus` carries the verdict and the per-component states (`components: Vec<(Component,
ComponentState)>`), so the UI can name the missing or disagreeing component. The UI sees them in the
`status` of every snapshot frame (`UiFrame.ride.status`, ADR-0001 §4.3, #588), coalesced to the latest value at
the frame's send. Until #588 step 3 it is the `status` of a `StreamFrame`, re-read by `ride_status()` after a
`resync`.

A record second is excluded from compliance when any of its four ticks is `suspect` or `not_following`.
Excluding `suspect` covers the detection delay, so nothing is rewritten afterwards (no rollback, ADR-0001
§5). The page-25 target-limit flags are a separate `RideStatus` field (§7.6) and never enter this machine.

**Guarantees.** These hold for replies arriving with latency ≤ r. Each one is checked by the model, either
as an invariant over every reachable state or as a named scenario.

1. **Stuck component.** Suppose replies about c arrive every `P_c` and echo a value V that c has not
   desired in the last `L`. Then the aggregate is `not_following` no later than `L + 2·P_c + T_mismatch + r`
   after the later of activation and the last instant c desired V: 6 s + r for ERG, 8 s + r for a SIM
   component. Desired changes in between, at any rate, change nothing.
2. **Missing component.** A required component without a reply for `T_unknown(c)` of required time is
   `silent`. The aggregate is then `not_following` if any sibling is not silent, and `unknown` if all are.
   It is never `following` (A3/A4).
   - Mode toggling cannot restart this clock (C9) unless the component stays unrequired for more than
     `T_unknown(c)`. Then it is a new requirement and must verify from scratch, so it can still never be
     masked as `following`.
   - Lagging replies are not a separate class: an echo of a value desired within `L` is an Agree for its
     own component. It never refreshes another component.
3. **Decision deadline.** A required component that receives a reply at least every `P_c` reaches
   `following` or `not_following` within `T_decide(c)` of becoming undecided. That moment is its start, or
   the first unmet desired value after it was `following`. Since desired changes are not inputs, no
   transition rate can defer the deadline. The model's fair component walks measure a maximum of 6 s
   (`P_c` = 1 s) and 10 s (`P_c` = 2 s) against bounds of 7 s and 10 s.
4. **Recovery.** Suppose that, from any state, every required component c again gets agreeing replies
   exactly every `P_c`, the first arriving at `first_c`. Then:
   - Component c is `following` no later than `first_c + V_c`, where
     `V_c = P_c · max(N_follow − 1, ⌈T_verify / P_c⌉)`. That is the arrival of the `N_follow`-th reply
     once the span reaches `T_verify`: `V` = 2 s for ERG and resistance, and 4 s for each SIM component.
   - The aggregate is `following` no later than `max_c(first_c + V_c)`.
   - The bound is reached exactly when no agreeing streak precedes the run, e.g. after silence.

   In ERG this is 2 s after the first reply. In SIM the echo schedule puts the two components' first
   replies at most `T_poll` apart. The aggregate is therefore `following` no later than
   `T_poll + 4 s` = **5 s** after the first reply of either component, and exactly 5 s after silence.
   Example: wind at 10, 12, 14 s and track at 11, 13, 15 s give `following` at 15 s. Arrival jitter of
   the last reply adds to the bound directly.

   Stale or silent components do not block each other, because each records its own evidence (C2). The
   model checks this bound as an aggregate-deadline invariant in its fair walks and asserts it exactly in
   two scenarios.
5. **Single replies.**
   - One observation never produces `following`, from any state and whatever its content.
   - Agreeing observations that all arrive within less than `T_verify` never produce it either.
   - One Disagree never produces `not_following`.
6. **Leaving `not_following`.** A component leaves `not_following` only through its own verification (C3),
   silence (C7) or `Deactivate`. A new target does not end it.
7. **Silence.** A trainer that sends no reply is `checking` for `T_unknown(c)` (5 s for ERG and resistance, 9 s for SIM
   components, so 9 s in SIM where both components must be silent) after each `Activate`, then `unknown` (A2)
   until a reply arrives or the machine deactivates. A trainer that never answers page 70 (the #44 check-3
   fallback) therefore shows `checking` for the first 5 s (ERG) or 9 s (SIM) of every activation and `unknown`
   after that.
8. **Repeated rides.** Activity depends only on the link and the desired mode, so a second ride on an open
   connection activates and verifies exactly like the first.

**Desired-state classes (for settle only).** The engine still classifies each desired change once, but
only §7.8 settle uses the class. The following machine ignores it (see Desired history above).

| Change | Class |
|---|---|
| Mode kind change (ERG ↔ SIM ↔ resistance ↔ `Free`), including ERG release to `Resistance { pct: 0 }` (§7.4) and ERG (re-)engagement, which starts the soft start | `Transition` |
| Block boundary whose start target differs from the previous block's end target (§7.8 a) | `Transition` |
| Manual ± or coach change (§7.8 b) | `Transition` |
| Rider-set SIM grade or resistance from the free-ride/sim control (§7.9) | `Transition` |
| Ramp update inside a block (§7.3, per tick since #585), soft-start update after its engagement (§7.4–7.5), HR-steering update (§7.7), every eased update of the commanded target (§7.10, #585) | `Continuous` |
| Block boundary with an equal target, keep-alive re-send, `SetRider` (page 55) | none (the desired mode is unchanged) |

**Tests required.** These are listed on #32 (machine and engine) and #43 (driver), and form the acceptance
for those issues.

- *Model (this PR):* `python3 docs/adr/models/trainer_following.py` (about 40 s). CI runs it as the
  `following-model` flake check, which passes it this ADR file; locally it is `just model`. Because the
  components are independent by construction, it verifies the design compositionally, and every walk is
  exhaustive:
  - **Table order.** It parses the component table of this section. The check fails unless:
    - the row ids are C1–C9 in order;
    - the reply rows C2–C6 appear in the order of the model's `REPLY_ROWS`, which drives the model's
      evaluation;
    - the input classes (Agree, Disagree) match;
    - exactly C2 is marked as the pre-step.

    A literal implementation of this table is therefore the checked model.
  - **Component walk.** One component machine (C1–C9) runs to the fixpoint. At every step the requirement
    can start, stop or resume, and the reply can be none, Agree or Disagree. An independent monitor, driven
    only by the raw inputs, checks in every reachable state:
    - **(a)** two Disagree replies `T_mismatch` apart with no verification between them give
      `not_following`;
    - **(b)** `following` requires `N_follow` Agree replies spanning `T_verify` since the last
      disagreement, silence or re-requirement, so a single stale reply or a burst never verifies;
    - **(c)** that evidence while the component is required and not silent gives `following`, so
      recovery always completes;
    - **(d)** `silent` holds exactly after `T_unknown(c)` of required time without a reply, and requirement
      toggles cannot restart that clock;
    - a single Disagree never gives `not_following`;
    - `not_following` ends only through verification, silence or a fresh start.
  - **Fair component walks**, with replies every `P_c` = 1 s and 2 s, check the decision deadline. The
    maximum measured is 6 s against a bound of 7 s, and 10 s against 10 s.
  - **Aggregate check.** A1–A6 hold over every combination of component states. `following` is reached
    only when every component is; a silent component next to a talking one gives `not_following`; all
    silent gives `unknown`.
  - **Routing check.** R2–R5 hold over every pair of modes, every history age and every reply: a reply
    changes only its own component (R2/R3), every required component (R5) or none (R4), and it agrees
    exactly when its value is current or was desired within `L`.
  - **Whole-machine walks** compose the components. In every state they check activity **(e)**, the
    end-to-end versions of (a)–(d), and the deadline:
    - "erg" runs to the fixpoint, with link loss and `Ready`, ride start and stop, ERG changes, failing
      replies, foreign pages and silence;
    - "erg" fair also runs to the fixpoint;
    - "sim" fair runs to the fixpoint, with grade changes, ERG ↔ SIM toggles and per-component replies;
    - both fair walks also check the **aggregate recovery deadline** (guarantee 4): in an unbroken run of
      agreeing replies with an unchanged set of required components, the aggregate is `following` once
      every component's first reply of the run is `V_c` old. They also check that the SIM components join
      such a run at most `T_poll` apart;
    - "sim" free covers every input sequence of length ≤ 6. The free SIM space has about 1 M states at
      the fixpoint, too slow for CI. The components it composes are each covered to the fixpoint above.
  - **Named regression scenarios**, one per pre-mortem counterexample:
    - #46 r2 `200→250→200` stale reply;
    - #54 r1 ramp with a stuck trainer, single stale reply, and burst;
    - #54 r2 transition storm, second ride without reconnect, and SIM with wind echoes only;
    - #54 r3 stale components recover, lagging track echoes cannot mask missing wind, and transitions do
      not block verification;
    - #54 r4 SIM recovery with phase offset (astra's case: following exactly at 15 s), and ERG recovery
      exact;
    - ERG ↔ SIM toggling cannot mask track, silent trainer, and reconnect mid-ramp.

    `r54_3_stale_components_recover` and both r4 scenarios assert the guarantee-4 bound with equality.
  - **Mutation check (done once, for this PR):** a single reply verifying, dropping the evidence-age half
    of C2, and C8 clearing the episode are each caught by the walks.
- *#32, Rust implementation of the machine:*
  1. The model's named scenarios, ported as unit tests with the same inputs and the same expected
     verdict sequence.
  2. Proptest refinement: for generated input sequences (the model's alphabets, plus sub-second jitter and
     latency 0..r), the Rust verdict sequence equals the model's. The model is invoked as a test oracle
     through a fixture file generated by the model, not at run time.
  3. Every guarantee above (1–8) as a property, including transition storms at every tick, ERG ↔ SIM
     toggles faster than `T_unknown(c)`, and recovery after silence.
  4. Compliance: exactly the seconds with a `suspect` or `not_following` tick are excluded.
  5. Classification: every desired change gets exactly one class, and the `Transition` set equals the §7.8
     settle triggers.
  6. Determinism and catch-up: the same timestamped inputs give the same outputs whether ticks run live or
     as a burst after a stall (ADR-0001 §5).
- *#32, engine scenarios with `SimTrainer`.* Its `Observed` emission gets fault modes: stuck echo, echo lag
  d, injected stale replies, silent page 71, and a dropped SIM page 50 or 51. The scenarios:
  - a ramp with a stuck echo reaches `not_following`, and compliance excludes it;
  - with lag < `L` the ramp stays `following`;
  - a reconnect mid-ramp goes `unknown` → `checking` → `following`;
  - a second ride without reconnecting verifies;
  - ERG → free ride with page 51 dropped reaches `not_following` naming `track`.
- *#43, driver (FE-C):*
  1. **Poll cadence.** For arbitrary command sequences through the 4 Hz writer, a page-70 request for page
     71 is written every `T_poll` (± one tick; −1/+2 ticks with a pending SIM pair) while a controlled
     mode is active, never otherwise. At most one is written per tick, never on consecutive ticks; a
     pending single-page control value is deferred at most one tick.
  2. **SIM echo schedule.** In steady SIM, page 50 and page 51 are each written every 2 s, 1 s apart, and
     each is followed by the request on the next free tick. Replies from a faithful fake transport alternate
     between wind and track echoes.
  3. **Write latency.** A desired-mode change reaches its control write within 2 ticks (both SIM pages
     within 2 ticks when both changed). This is the writer's share of the `L` budget.
  4. **One reply, one observation.** Every received page 71 gives exactly one `Observed`, in arrival order,
     with `at` = arrival `MonoTime`. The driver never synthesizes, deduplicates, reorders or drops
     observations.
  5. **Echo decoding round trip.** For pages 48/49/50/51, `encode(page)` → echo bytes 4–7 →
     `ObservedControl` equals the `grid_key` projection of the mode that produced the page. Page 55 and
     unknown pages give `NotControl(page)`. All status byte values decode, and unknown ones become `Other`.
  6. **Replay.** The #44 check-3 capture, replayed through `ReplayTrainer` into the machine, gives
     `following` for its steady ERG and SIM segments. Every stale echo in it (an echo of a superseded value) is at
     most `L` old, measured from the first write of the superseding value plus the writer delay, and the first
     echo of each changed value arrives within `T_unknown(c)`; each SIM component gets a reply within
     `T_unknown(c)`.

## 5. Decision: sensor sources, discovery, pairing memory

- **One telemetry source per ride, never mixed.** For an FE-C-controlled trainer the source is FE-C
  **page 25** (power, cadence, accumulated power, trainer status, target-limit flags) plus **page 16**
  (speed, distance). Reasons: it is the link we must hold anyway for control; it carries the target-limit
  flags the ERG policy needs (§7); accumulated power + event count survive dropped notifications (below).
  **Gap filling:** between two received page-25 frames, `Δaccumulated / Δevents` (both modulo their
  rollover: 65 536 W and 256 events) is the exact *average* power of the missed events, not their
  individual values, so kJ stay exact but per-second means inside the gap are estimates. The engine fills
  only gaps shorter than the 2.0 s loss threshold (§6) with that average and marks those seconds
  `estimated` in the record (ADR-0001 §6); seconds wholly covered by received frames are exact. Longer gaps
  are dropouts: `null`, no filling. After a reconnect or an event-count jump that is not plausible for the
  elapsed time (more than 4 events per 250 ms), the first frame starts a new baseline; no delta is taken
  across it. Cycling Power 2A63 and CSC 2A5B
  are **not subscribed** during FE-C rides. The source is recorded in `ride.telemetry_source`.
  Acceptance in HIL check 5: page 25 arrives at ≥ 2 Hz and its per-second mean power agrees with 2A63
  within ±1 W; otherwise the ADR is amended to use 2A63 for telemetry.
- **Heart rate:** Heart Rate Service `0x180D`, characteristic 2A37 (bpm, sensor contact, RR intervals in
  1/1024 s converted to ms). The HR byte in FE-C page 16 is ignored (it relays ANT HR, not our strap).
- **Discovery:** btleplug scan with a service filter `[6e40fec1…, 0x1826, 0x1818, 0x180D]`, then
  post-filtered and classified on every platform: FE-C service → `FeC` trainer; FTMS without FE-C →
  `Ftms` (M3, #45; shown as "not yet supported" in v1); HRS → HR strap. Cycling-Power-only devices are
  ignored in v1.
- **Pairing memory** (`device` table, ADR-0001 §6): platform peripheral id (CoreBluetooth UUID on macOS,
  stable per host), advertised name, and DIS serial (2A25) + model. Reconnect tries the stored platform id
  first, then a scan matched by name + serial. **#44 Part A:** btleplug resolves only peripherals the central has
  already seen in the current process (a fresh process with the stored id gave `NotFound`; after a scan the
  same id resolved), so the id-first path works only after a scan and the scan is the normal path. The id
  was identical across separate processes. No BLE bonding: connect, subscribe and control writes worked
  with no pairing prompt (confirmed on the NEO; HR strap still to confirm).
- **Single central:** while crank is connected, no other app can control the NEO, and while another app
  (Zwift, Tacx app, a second crank process) is connected, crank cannot. When crank connects, holds and
  releases the devices is §5.1 (amendment, #435); the devices view offers "Release trainer". If a remembered trainer is not seen during a scan, the UI says so with the likely
  causes (another app connected, trainer asleep or unpowered) while the scan continues. Within crank,
  the ride lock (ADR-0001 §2) prevents two crank processes from competing.

### 5.1 Connection lifecycle and speculative connect (amendment, #435, 2026-11-02)

**Context.** `ride_load` connects the paired devices before it builds the engine (`core.rs` `Core::connect_links`). It
connects the trainer, then the strap, one after the other, each bounded by `CONNECT_TIMEOUT` (15 s). Each connect
resolves its peripheral first (`central.rs` `resolve`): a lookup of the adapter's list, then a scan of up to
`RESOLVE_SCAN` (4 s) when the adapter does not list it, which after launch it never does (#206-3: btleplug resolves only
peripherals this process has already seen). Then GATT connect, discovery, subscribe, the DIS read, page 55, a fixed
250 ms wait and the page-54 reply, awaited for up to 2 s (`driver.rs` `FecTrainer`). From code reading, not yet
measured: about 4–8 s typical and about 30 s worst case, while the UI shows "Loading ride…". The owner's direction on
#435 is speculative connect: connect while a ride is likely, as a photo uploads while the caption is still being
written, and let go when it is not. The constraints are those of §5: one central at a time on the NEO (other apps, HIL
check 10's second central), and the strap's coin cell. This section replaces the "connects when the rider enters
pre-ride or ride, stays connected while the app is open" of "Single central" above.

#### 5.1.1 States and who owns a link

Each paired device (trainer, strap) has one **link phase**, owned by a new core component, the **link keeper**
(`crank-core`, beside the session; one per `Core`):

| Phase | Meaning |
|---|---|
| `cold` | not connected, no attempt running |
| `searching` | resolving the peripheral (adapter lookup, then the shared scan) |
| `connecting` | GATT connect, discovery, subscribe, DIS read and identity check (`Pairing::verify`) |
| `handshake` | trainer only: page 55 written, page-54 reply awaited |
| `warm` | `Link(Ready)` reached; the keeper holds the link and drains its events |
| `not_found` | the last attempt failed (not seen in the scan, connect failed, identity mismatch, timeout); kept until the next attempt |
| `riding` | the link was handed to a ride's session (§5.1.4); the keeper no longer owns it |

Ownership is one way: **keeper → session**, at `ride_load`. A session never hands a link back. The ride's end
releases its links exactly as today (end mode, release, disconnect: §7.9, `LinkRelease`), and the phase becomes
`cold`. If a warm view is shown again, the keeper warms up again from `cold`.

**The ride's hold makes the keeper active again only after the ride's links are handed back** (#573). The session
keeps the keeper's hold until its drivers have closed their event streams (the peripherals are handed back; at most
`RELEASE_TIMEOUT`, as for pairing); only then is the hold given back (`Released`). This holds for every way a session
ends: an End, a discard, a forced end, a dead engine, and a load that fails, is cancelled or panics after the links were
handed to it. Giving the hold back at the reap instead let a load racing a "Release trainer" discard start an attempt
while the ride's link was still connected, which the driver refuses ("driver already connected") and which left the
trainer `not_found`. Whoever waits for a ride's release (a replacing load, `ride_end`, the keeper's discard) therefore
acts on a keeper that has the `Released` report before anything it sends next, and the keeper applies its own reports
queued before a core message ahead of that message. All of §6 and §7 stays attached to the
session and is not touched: reconnect backoff, `RideGate`, end mode, forced end, command gate.

**The keeper's ride states (implementation, #469).** Beside the per-device phases, the keeper is in one of three ride
states, and every input has a defined transition in each (the state machine's matches have no catch-all arm, and a
test enumerates every state × input):

| Ride state | Meaning | Leaves it |
|---|---|---|
| `Free` | no ride: the keeper is active (warm-up, cool-down, scan) | the handover → `Handed` |
| `Handed` | the links are handed to a load that has not installed its ride yet (its engine's `Load` is under way, bounded by 1 s) | `Loaded` (the ride is installed) → `Loaded`; `Refused` (the load was cancelled before it took the links: they come back `warm`) → `Free`; `Released` (the load failed after taking them: they are gone, `cold`) → `Free` |
| `Loaded` | a ride holds the links, started or not | `Released` (the ride's end or discard, once its links are handed back) → `Free`, every link `cold` |

In `Handed` an intent is **recorded**, never dropped, and applied the moment the load resolves: on `Loaded` as in
`Loaded` (`Sleep` discards the unstarted ride; `RiderRelease` unloads it, releases and latches), on `Refused` or
`Released` as in `Free` (a release, the latch, or the intent and its timer). Which recorded intent stands (architect
decision on #520, 2026-11-06; this is the one statement of the rule):

- the latest intent that is no release wins;
- of two releases the stronger is kept (`RiderRelease`, then `Sleep`, then `Devices`, then `Hidden`), whatever their
  order;
- a later intent that is not a rider action (visibility or focus: `Likely`, `Left`, `Background`) never overrides a
  recorded release;
- a later **rider action**, "Ride this" (a load) or Retry, **supersedes** it: the recorded release, a recorded
  `RiderRelease` and its latch included, is cancelled and answered `Conflict` ("superseded"). The rider action then
  proceeds as in `Free`. This is the latch's own rule (§5.1.3: it lasts until the rider asks for a ride).

What is order-independent, and what is not: a rider action supersedes a **recorded** release; it cannot undo an
**applied** one. So a load gets its ride whether it reaches the keeper before or after the links come back (either the
release is applied first and the load then clears the latch and connects again, or the load supersedes it). But a
release that resolution applied stays applied. Written out for a `Sleep` around the load's resolution:

- `Sleep`, then Retry, then `Loaded`: the Retry superseded the recorded `Sleep` (the rider acted, so the Mac was awake),
  and the unstarted ride is kept;
- `Loaded`, then `Sleep`, then Retry: the `Sleep` was applied on `Loaded` and discarded the unstarted ride; the later
  Retry does not bring it back.

Both follow the rule; neither is a race the keeper resolves.

A pairing change in `Handed` marks the device's handed link stale: if it comes back (`Refused`), it is released, and
the new pairing starts `cold`. A change of the rider configuration in `Handed` is applied when the trainer comes back:
a trainer link connected with the old configuration is reconnected (a ride that loaded keeps its link). A quit in
`Handed` releases links that come back. A load that arrives in `Handed` waits for the links to come back or to be
released; if the ride is installed instead, it fails.

#### 5.1.2 Warm-up: when and how

**Intent.** The UI reports the rider's intent; the core owns every timer and decision. `links_intent(intent)` is a
facade command (ADR-0001 §4) with `LinkIntent`:

- `Likely`: the window is visible and focused, and it shows a **warm view**: Today, Workouts (list or a selected
  workout) or the Ready sheet (DESIGN §5.1, §5.4, §5.7). The UI sends it when one of these appears or gains focus,
  and again on rider input while it is shown, at most once per 30 s. On the Ready sheet, while no ride is loaded
  (the load is in flight or failed), it is `Likely { ready: true }`, which holds without input (§5.1.3).
- `Left`: the window now shows another view (History, Review, Settings other than Devices, Onboarding). This starts
  the idle timer (§5.1.3).
- `Background`: crank is no longer the frontmost app while its window stays visible. This starts a 60 s grace
  timer (§5.1.3); a `Likely` within it cancels it.
- `Release(reason)`: cool down now (§5.1.3). The reasons are `Hidden`, `Sleep`, `Devices` and `RiderRelease`.
- `Retry`: the rider pressed Retry on a chip (§5.1.4): attempt every paired device that is `cold` or `not_found` at
  once, scan continuously again, and clear the `RiderRelease` latch. It is a `Likely` too, keeping a standing
  `ready`.

**While a ride is loaded or active the keeper is inactive.** It ignores every `Likely`, whatever any window shows,
and warms up no device. The session owns its links (§5.1.4). A strap that missed the load stays out of that ride
(#450). The core still counts the throttled `Likely` refresh of the Ready sheet as rider input for `T_abandon`
(§5.1.3): only the keeper ignores it.

On `Likely` the keeper starts an attempt for every paired device that is `cold` or `not_found`, **trainer and strap in
parallel** (two tasks, never one after the other). A `not_found` device is attempted only by a **fresh** `Likely`, one
that follows another intent (or none); the throttled refresh of a `Likely` that stands retries nothing, so rider input
never becomes a connect timer against an absent device (implementation, #469). Each attempt is one `connect` of the existing driver, bounded by
`CONNECT_TIMEOUT`. A device with no pairing has no phase and gets no attempt.

**Handle reuse (an assumption, to be measured).** Both attempts resolve through `resolve`, which looks the
peripheral up in the adapter's list before it scans. #206-3 showed only that an id resolves after a scan **in the same
process**. It did not test the lookup after the device was disconnected, or after the scan that saw it stopped, and
`resolve`'s own documentation (`central.rs` `resolve`) says the adapter lists a peripheral "only while it is
connected or was seen by a running scan". So the lookup may well fail after a cool-down or once a Devices scan has
ended, and the attempt then scans. The design assumes nothing beyond that: a failed lookup costs one scan of latency
(about 0.3 s typical for the NEO, at most `RESOLVE_SCAN`), never safety, because identity is checked after connecting
either way (`Pairing::verify`). The `via=lookup|scan` field of §5.1.6 measures how often the lookup works, and
sub-issue 1 (§5.1.7) verifies it on hardware. The NEO advertises about 3.5 times per second (Part A, #206-1: 104–108 advertisements in 30 s), so that scan
normally ends well inside `RESOLVE_SCAN`. The two attempts share one adapter scan (`central.rs` `RESOLVE_SCAN` notes
that the scan is shared). No platform id is "connected without a scan" from a previous process: #206-3 showed that
btleplug cannot do that, and it is not attempted.

**Retries while likely.** A `not_found` device is retried while intent is `Likely`. The trigger is the device's next
advertisement in the shared scan, not a connect timer, so no connect loops against an absent device. The scan runs
only while a paired device is `not_found` and intent is `Likely`, and it is **capped**:

- it scans continuously for the first `SCAN_CONTINUOUS` = 30 s after a device becomes `not_found`;
- then it scans in windows of `RESOLVE_SCAN` (4 s) every `SCAN_PERIOD` = 30 s, a duty cycle of about 13 %. The first
  window opens one period after the continuous scan ended (at 60 s, 90 s, … after the device became `not_found`);
- it stops when intent is no longer `Likely`, when every paired device is `warm`, or at cool-down;
- an advertisement starts at most one attempt per device per scan window (the continuous scan counting as one
  window), and the failure of an attempt an advertisement started does not restart the cap. Only a device that becomes
  `not_found` otherwise (a failed attempt of a `Likely`, a load or Retry, or a lost warm link) restarts it. A device that
  advertises but never connects therefore costs at most one connect per window, not one per advertisement (#469).

**Cost of the cap.** An unbounded scan is a real cost while a NEO is held by another app and a warm view stays open.
Active scanning keeps the Mac's Bluetooth radio receiving, and every scan response is a request from crank. On a
MacBook, the radio is shared with Wi-Fi in the 2.4 GHz band and with the other app's connection to the NEO. Its
power draw is small next to the display, but it is not zero, and it is spent for hours on a device that cannot come.
The cap keeps detection prompt where it matters: a strap put on, or a NEO the other app just let go of, is seen within
30 s plus one window, at most about 34 s. A rider who knows the device is back presses Retry, which scans
continuously again. These values are starting values, measured in Part B (§5.1.6).

A strap that sleeps without skin contact therefore warms up when
the rider puts it on. A trainer held by another app does not advertise, so it stays `not_found` (§5.1.5).

**What warm-up runs: the full connect, up to `Link(Ready)`.** This includes the DIS identity check, page 55 and the
page-54 capabilities. It is not a GATT connection alone. Pages 80/81 are not requested, today or here: identity is
the DIS serial and model (§5). The reasons:

- **Latency.** GATT alone would leave subscribe, page 55, the fixed 250 ms and up to 2 s of page 54 on the ride-start
  path, which rules out a start under 1 s.
- **Honesty.** A `warm` chip that says "Trainer: ready" must mean that this is the paired unit (serial checked) and
  that it answers FE-C (page 54 replied). A GATT connection to a same-named unit, or to a trainer that does not answer,
  is not ready.
- **Cost.** Once the GATT connection exists, holding the handshake's result costs nothing more. The NEO's single slot
  is taken either way, and a subscribed but silent link has no writes (§5.1.3). The strap's HR notifications (about
  1 Hz) feed the Ready sheet's HR row (DESIGN §5.4), which is wanted.

The rider configuration goes out as page 55 at connect, and `SetRider` on a live link is a protocol fault (§4.4). So
a change to rider or bike mass, or to wheel size, while the trainer is `warm` makes the keeper reconnect it: release
it, then warm it up again.

#### 5.1.3 Connected is not controlling; cool-down

**Nothing is written while warm.** After `Link(Ready)` the keeper sends no `TrainerCommand` and the driver writes
nothing:

- no control page (48–51);
- no page-70 request (polls run only while a controlled mode is active, §4.4);
- no page-55 re-send, and no keep-alive (there is no current control page to keep alive).

The connect handshake's page 55 and page-70 requests (for page 71, at most three, §6.1.1, then for page 54) are the only writes of a warm period. They are
configuration and a request, not control. In particular, **page 48 at 0 % is not written**. Writing it would make
`warm` a controlled state with an owner of control, a keep-alive and an active trainer-following machine, which is
exactly what "connected ≠ controlling" excludes. It would also protect nothing:

- a fresh connection already reports page 48 at 0 % before any control page (Part A, §4.4: echo `FF FF FF 00`);
- a crank ride normally ends with `Resistance { pct: 0 }` delivered before its links go (§7.9). **The exceptions:**
  - a forced end whose end mode is not taken within its 500 ms (FM-FIN-02's stalled write);
  - a disconnect that timed out (#335), where the end mode may or may not have reached the trainer;
  - a crashed or killed process, which sends nothing.

  In each case the trainer keeps whatever it last applied, and a link is never handed back to the keeper anyway
  (§5.1.1);
- whatever another app or an exception above left behind is the trainer's state without crank, the same as with
  crank closed.

The conclusion does not rest on those endings. Nothing is written while warm, so a warm link never adds resistance or
torque to anything: it leaves the trainer exactly as it found it. Clearing a leftover state is the job of the next
ride's own engagement, which is unchanged (§7.5: `Erg { target_w: 0 }` from the first tick until cadence).

Every safety rule of §6 and §7 arms when the session takes the link, exactly as today:

- the engine's first `SetMode` (`Erg { target_w: 0 }` until cadence, then the soft start, §7.5);
- `Activate` of §4.4.1, because the session receives the link together with its current state, `Ready`, and never
  infers that state;
- the reconnect loop behind `RideGate` (§6).

The keeper reads only telemetry while warm (the latest sample per device, for the chips). It drains both event
streams: the drivers `try_send` into bounded channels, and a full channel would become a fault.

**Cool-down.** A `warm`, `searching`, `connecting` or `handshake` device is released, and becomes `cold`:

- **after `T_cool` = 5 min without a `Likely`**: after `Left`, or on a warm view with no rider input (the throttled
  refresh above) for 5 min. **The Ready sheet is exempt from the input rule**, but only for the keeper's own links:
  while the load is in flight or has failed (`Likely { ready: true }`), the links are held without input, because the
  rider is about to ride. Hiding, the background grace and sleep still apply to those keeper-owned links. Once the
  load succeeds the links are the session's, and the rules below do not apply;
- **after the 60 s grace on `Background`**: crank is no longer the frontmost app, also while its window stays
  visible. A `Likely` within 60 s cancels it, so a quick switch to another app costs no reconnect;
- **at once on `Release`**, with these reasons:
  - `Hidden`: the window is minimised or the app is hidden.
  - `Sleep`: the Mac is about to sleep. `crank-desktop` observes `NSWorkspaceWillSleepNotification`; other platforms
    are #41.
  - `Devices`: Settings → Devices is opened. Pairing needs the devices free (`device_pair` connects itself), and a
    connected NEO does not advertise, so the Devices scan would not list it.
  - `RiderRelease`: the Devices view's "Release trainer" (#314 point 2). It also **latches**: no automatic warm-up
    of that device until the rider asks for a ride ("Ride this", Retry) or relaunches the app.
    **With a ride loaded (architect decision on #435, 2026-11-05; the owner may override).** On the Ready sheet with a
    ride loaded but not started, "Release trainer" is reachable: it unloads that ride (back to choosing a workout,
    the path of Cancel, as `T_abandon` below), its links are released, and the latch is set, so there is no silent
    re-acquire until the rider asks for a ride again. During a started ride (riding or paused by the rider or by
    the engine) it is **not** reachable: the ride owns the trainer and the keeper is inactive, so `links_intent`
    refuses it with `Conflict` and changes nothing; the rider ends the ride first, and the ride's own end releases
    the trainer (§7.9). A ride whose Start was sent counts as started, also when the Start races the release past
    the core's own check: the discard then finds it started, and the release answers `Conflict`.

**What `links_intent` answers (#469).** It answers once the intent is applied and what it releases is released: the
keeper's links (each release bounded by 2 s), a cancelled attempt (once its connect is dropped), or a loaded ride it
discards (the bounds of the end path, §7.9). An intent recorded in `Handed` (§5.1.1) is answered when the load resolves
and the intent is applied; that wait is bounded by the load's own bounds (`Load` within 1 s). It is never answered `Ok`
for an intent it has not applied. It answers `Conflict` for `RiderRelease` while the ride holds the trainer, for one
whose discard found the ride started, for `Likely` or `Retry` after the quit, and for a release recorded in `Handed`
that a later rider action superseded (§5.1.1; it was never applied).

**After the quit nothing acquires a link (#469).** `Shutdown` lets every keeper link go, and from then on no transition
may connect or hand over: the keeper's single point of emission drops any attempt and turns a handover back, and a load
still waiting gets its failure. A load that waited in `Handed` and links released after the quit connect nothing.

The release is the driver's bounded disconnect (§7.9, #304). A disconnect that timed out leaves the same residual as
there (#335). An attempt that is still connecting is cancelled, and the cancelled connect disconnects the half-open
peripheral (#304).

**A loaded ride owns its links (architect decision on #451, 2026-11-03; the owner may override).** When `ride_load`
succeeds, the links are `riding` and the **session** owns them until one of three things happens: the ride is
discarded (Cancel on the Ready sheet), it ends, or the app quits. Focus, hiding, the background grace and `T_cool`
never release a loaded ride. Holding them writes nothing, the same as warm: nothing is armed before Start (the
ride's first `SetMode`). Two rules bound an **unstarted** loaded ride:

- **Abandoned load.** It is discarded, and its links released, after `T_abandon` = 10 min without Start and without
  rider input on the Ready sheet (the throttled refresh above). The core runs this timer, not the UI.
- **Sleep.** `Release(Sleep)` discards it, because a load that sleeps through is stale.

Both go through the same path as Cancel (`ride_end` on a loaded ride, §7.9). That discard checks, under the same lock as
its `Stop`, that the ride is still loaded and that no Start was sent for it (`ride_start` marks it under that lock before
it sends Start), so a discard and a Start that race never end a ride the rider started. A discard that does not go through
(the Start came first, then failed, or the ride was gone) re-arms `T_abandon` from then, and a later `Sleep` discards
again; a `RiderRelease` whose discard did not go through answers `Conflict` and does not latch. A **started** ride follows §6 and §7
unchanged: it keeps its links through focus changes, hiding and background (sleep during a ride is #51).

**Quit, `Core` drop and crash while warm.** Warm links are the keeper's, so no ride's end mode covers them, and none is
needed: nothing was written.

- **Quit.** `Core::shutdown` (the quit path, §7.9) releases the keeper's links in parallel with ending any loaded ride.
  It is an orderly, bounded driver disconnect (`DISCONNECT_TIMEOUT`, 2 s) with **no write** of any kind, inside the 3 s
  quit cap. An attempt still connecting is cancelled and its half-open peripheral released (#304). The `Exit`
  backstop runs the same shutdown.
- **`Core` drop.** Dropping the keeper drops its links, which disconnects them through the drivers' cleanup with no
  write. On macOS, where the event loop may exit without destructors, process exit releases the radio.
- **Crash.** A crashed or killed process writes nothing. The OS drops the link, and the NEO stays as it was. While
  warm, that is the state it was in before crank connected.

**Background grace and the timer values (architect decision on #451, 2026-11-03; the owner may override).** The idle
timer runs only while crank is frontmost. Going to the background releases after 60 s (above). So `T_cool` never holds
the NEO against the phone app or check 10's second central for more than that grace. A rider who wants the trainer
for another app at once uses "Release trainer" or hides crank (`Hidden`); check 10's procedure hides crank. The 60 s
grace trades the other app's wait of up to a minute against the reconnect that every quick switch would otherwise
cost. The values for `T_cool`, the grace and the scan cap are recorded as decided, and each is a constant the owner
can change. For `T_cool`, what remains is weighed below:

- **Reconnect cost.** Going cold costs one reconnect: GATT, the handshake and its fixed 250 ms, plus a scan if the
  lookup fails (the assumption above). This is estimated at 1–3 s (to be measured, §5.1.6) and shown on the Ready
  sheet (§5.1.4).
- **Strap battery.** A connection costs some of the coin cell's life. Bounded at 5 min per idle period, it is small
  next to a ride.
- **Rider behaviour.** A rider who glances at History or reads a workout for a few minutes and then rides should not
  wait.

1 min would reconnect on most such detours; 15 min would hold the strap through an abandoned session. 5 min is a
starting value: HIL #44 Part B logs the keeper's timings (§5.1.6), and the owner may change it.

#### 5.1.4 `ride_load`, failure UX and status

**`ride_load` uses the keeper.** For each paired device, `ride_load` acts on its phase:

- `warm`: the link is taken. No connect and no wait.
- `searching`, `connecting` or `handshake`: that attempt is awaited, never a second connect.
- `cold` or `not_found`: an attempt starts now, in parallel with the other device's.

The trainer is required, as today (`DeviceUnavailable` when it fails). The strap is optional: one that is not
`warm` once its attempt has ended gives a ride without HR, as today. A strap that is found later joining the running
ride is not decided here (#450).

Details of the implementation (#469):

- The links are handed over once the trainer is `warm` and the strap's attempt has ended, both in one step, with the
  link's current state (`Ready`). When the trainer fails, the load fails at once and nothing is handed over: a strap
  that linked beside it stays the keeper's, `warm`, under the rules of §5.1.3 (the Ready sheet holds it).
- A load is a `Likely` (it keeps a standing `ready`, and starts `T_cool` otherwise) and clears the latch.
- A cancelled load that never took its links gives them back to the keeper, `warm`.
- A load that comes while the links are still handed to a load that has ended (its release or their return not yet
  reported to the keeper) waits for them; it never fails on that.
- The `device{kind,id}` span of a ride (ADR-0001 §7.1) opens at the handover; a warm-up's attempt runs before any ride
  exists.
- Pairing, forgetting and the Devices scan release the keeper's links first, as `Release(Devices)` does, whether or
  not the UI sent it: a connected NEO does not advertise, and pairing connects itself. A changed pairing makes the
  device `cold` (a forgotten one has no phase).
- A connect that panics fails its attempt like any other failure.

So the worst case of a load is one `CONNECT_TIMEOUT` (the longer of two parallel attempts), no longer the sum of two.
With both devices `warm`, `ride_load` performs no Bluetooth I/O. It must return in under 1 s, the target for "Ride
this" with warm links.

**Load phases.** `LoadProgress { trainer: LinkPhase, strap: Option<LinkPhase> }` holds each device's phase during a
load (`strap` is absent when none is paired). It is updated as each phase changes, so a Ready sheet opened over a cold
load shows per-device progress (DESIGN §5.4): "Trainer: searching… / connecting… / ready", "HR: not found — keeps
looking".

- **Today** (#561): it is `ride_status().load` (`crates/crank-core/src/dto.rs:193-199`, `:428-434`).
- **From #588 step 3:** the window's snapshot channel carries `loading: bool`, and the progress is the devices' own
  phases (`UiFrame.devices`, ADR-0001 §4.3.6). `LoadProgress` stays for the `ride_load` log line (§5.1.6) and the
  keeper's own use.

**Phases outside a ride, and one source per device (amendment 2026-11-09, #588).** From #588 step 3 the chips on
Today, Workouts, the Ready sheet and Settings → Devices read each device from **one** place: the `devices` of the
window's snapshot channel (ADR-0001 §4.3). Each entry is `DeviceView { paired, phase, link, sample }`:

- `phase` is the keeper's phase (§5.1.1); a device that is not `warm` has no sample.
- A device a ride holds has `phase: riding`, and the **core overlays** the ride's link state onto it (`link`:
  `connecting`, `ready` or `lost`). It reads it from the engine status that the same frame's `ride.status` comes from,
  so a loss and the pause it brings are in the same frame. From the hand-over until the session is installed there is
  no engine status yet: `link` is then `ready`, the state the link was handed over in, and the frame says
  `loading: true`, `ride: null`. The ride's values reach the page as the snapshot's series, not as a sample.
- The rule is per device: a strap that was not `warm` at `ride_load` stays the keeper's during the ride, in its own
  phase (`not_found`), beside the trainer's `riding`.
- When the ride's hold is released (an unload, a discard, the ride's end), the devices it held come back `cold`, with
  no sample; a device it never held keeps its phase.

Until step 3 the code follows #561's rule: a riding device is read from `StreamFrame.links` and
`device_links().link`, every other device from `LinkFrame`, and the Ready sheet combines both with
`RideLoaded.hr_linked` (`app/src/ride/ReadySheet.tsx:65-80`). The second writer the old text feared is not needed:
the core computes the overlay from the two inputs it already has (the keeper's view and the session's status watch).

**`links_intent` answers nothing (#588 step 2, #597).** `links_intent(intent)` returns `Result<(), ApiError>`. It is
answered at the same moment as today, once the intent is applied and what it releases is released ("What
`links_intent` answers", §5.1.3), with the same refusals (`Conflict`, `Storage`). Until #597 it answered the `LinkFrame`
its resolving step published (`app/src-tauri/src/commands.rs:93-98`), and the page had to order those answers against
the channel's frames by `seq` (`app/src/ride/linkOrder.ts:7-10`, deleted in #597), which is how #577 arose. With no state in the answer the
**ordering rule is deleted**: the page applies and acks every frame. After an intent the UI changes on the next link
frame (within about 100 ms plus one IPC hop), not on the answer; #561's per-device split (`StreamFrame.links` for a
riding device, `LinkFrame` for the others) stays until step 3.

**The link channel until #588 step 3.** `links_open` opens one `Channel<LinkFrame>` per window (#561,
`crates/crank-core/src/keeper/channel.rs`): an ack window of 1 (`links_ack(id, seq)` for every frame received; an ack
of another `seq` is ignored, one for a channel the window does not hold is `NotFound`); each frame the complete state
when sent, so coalescing loses nothing; at most 10 Hz on the unscaled clock, the first frame at once; under 300 bytes
(`keeper/channel.rs:337-358`); `seq` the keeper state's number. Step 3 replaces it with ADR-0001 §4.3's snapshot
channel and deletes `links_open`, `links_ack`, `LinkFrame` and `device_links`.

**Failure UX.** Failures show as quiet chips, never as modal errors or toasts:

- "Trainer: connecting…", "Trainer: ready", "Trainer: not found — is another app using it?" (hedged until #314);
- the same for "HR".

Retry starts an attempt at once and clears a `RiderRelease` latch. The rider meets an error only when they ask for a
ride: a trainer that cannot be connected fails `ride_load` with `DeviceUnavailable`, and the Ready sheet shows it with
Retry (DESIGN §5.4). The visual design is #438.

#### 5.1.5 A trainer held by another app (#314)

A NEO connected to another central does not advertise, so its attempt ends `not_found` after the scan window. It is
retried on its next advertisement, which appears when the other app lets go. The keeper never tries to take a
trainer: there is no forced connect and no retry timer. Without #314's typed signal, "held by another app" and
"asleep or off" look the same, so the chip says "not found" with the hedged hint. When #314 adds the signal, the chip
names the other app's hold, and nothing else in this section changes. The other direction is §5.1.3: "Release trainer" or
hiding crank frees the NEO at once, and going to the background frees it after the 60 s grace.

#### 5.1.6 Observability

Every phase change is logged at INFO under the target `crank_core::links`, so a normal launch writes it to `crank.log`
(AGENTS.md, #411). Each line has `device` (`trainer`/`strap`), `from`, `to`, `ms` (time in the phase being left) and
`attempt` (per device, from 1). The phases timed are these:

- `resolve`, with `via=lookup|scan` (it measures the handle-reuse assumption of §5.1.2);
- `gatt` (connect and discovery);
- `identity` (subscribe and DIS read; for the strap also the identity check, `Pairing::verify`);
- `handshake` (trainer only: page 55 to the page-54 reply, then the trainer's identity check, which runs after it);
- `ready_total`.

Beside the phase lines:

- `intent` lines carry the intent and reason;
- `cool` lines carry the reason (`idle`, `background`, or a `Release` reason) and `held_s`;
- `scan` lines carry `mode=continuous|window` and `ms`, so the scan cap's radio time is measurable;
- `ride_load` logs `trainer=warm|awaited|cold`, the same for `strap`, and its own `ms` from request to answer.

HIL measures warm-up and load latency from these lines (Part B, #44): a warm "Ride this" under 1 s on the NEO, and
cold warm-up per phase. No timing is derived from the UI.

#### 5.1.7 Implementation sequence (sub-issues of #435, filed when this is accepted)

1. **Parallel connect.** `connect_links` runs the trainer and strap connects concurrently, and the phase log lines of
   §5.1.6 are added. This gives the cold-path win alone, with no lifecycle. It also **verifies the handle-reuse
   assumption** (§5.1.2) on the NEO and the strap. It records `via` for a lookup in each of three cases: right after a
   Devices scan, after that scan stopped, and after a disconnect. Results go to the HIL doc. If the lookup fails, the
   assumption is reworded and nothing else changes.
2. **Link keeper** (#469). The keeper's state machine (`crank-core` `keeper`): pure transitions over intent, the clock, link events, pairing and
   rider-config changes, and load or release. Also `links_intent`, `T_cool`, the background grace, the Ready-sheet
   exemption, the keeper's inactivity during a ride, `T_abandon` and the sleep discard of an unstarted ride, the scan cap, release on shutdown, the latch, handover to `ride_load` with
   the link's current state, event draining, and the sim latency model below. `Core::links_intent` is the facade
   method; its Tauri command and binding are wired with the contract (step 3), and the rider-config change input waits
   for athlete inputs (#247, #518): until then the configuration is the constant `RIDER`, and a load passes it.
3. **Contract.** `LoadProgress` in `ride_status`, `links_open` / `LinkFrame`, and the regenerated bindings (shipped,
   #561). **Amended 2026-11-09 (#588):** the contract is ADR-0001 §4.3's snapshot channel, reached in #588's steps:
   - step 2 (#597, shipped): `links_intent` answers `()`, and the `seq` ordering rule is deleted;
   - step 3 (#598): `UiFrame.devices` and `loading` replace `links_open` / `LinkFrame`, `device_links` and
     `ride_status().load`, with one source per device (the core's overlay, §5.1.4); `RideLoaded.hr_linked` is
     deleted.
4. **UI** (#471). Intent reporting (warm views, focus, visibility, throttled input), `crank-desktop`'s sleep observer, the
   chips, and Ready-sheet progress, styled per #438. It reads devices from their one source (§5.1.4). It starts after
   #588 step 2, and preferably after step 3, so that it is written once, against `UiFrame.devices`.

#### 5.1.8 Tests required (acceptance of the sub-issues)

`SimTrainer`/`SimHeart` get a **latency model**: a delay per phase (resolve, GATT, handshake), "never answers", and
"not advertising". Tests run on paused tokio time.

- **Warm start under 1 s.** Phase latencies are 3 s for the trainer and 2 s for the strap. `Likely`, then advance
  until both are `warm`; `ride_load` then answers within 1 s of virtual time with zero `connect` calls.
  `searching` / `connecting` at load awaits the running attempt (connect count unchanged).
- **Parallel bound.** With latencies a and b, a cold load takes max(a, b) ± one tick, not a + b. With the strap
  never answering, the load ends at `CONNECT_TIMEOUT` with the trainer linked and no HR, not later.
- **Idle cool-down disconnects.** After `Left` the devices are still warm at `T_cool` − 1 s and released at `T_cool`
  (driver disconnect observed, phase `cold`). A `Likely` in between restarts the timer. Every `Release` reason
  disconnects at once, mid-attempt included (the half-open peripheral is released). The latch blocks `Likely` until
  Retry or "Ride this".
- **Background grace.** After `Background` the devices are still warm at 59 s and released at 60 s. A `Likely` at 30 s
  cancels the release.
- **The Ready sheet holds.** With a failed load, `Likely { ready: true }` and no input for 30 min of virtual time,
  the keeper's links stay `warm`.
- **A loaded ride keeps its links.** With a loaded, unstarted ride, `Hidden`, `Background` past 60 s and `T_cool`
  past 5 min each leave the links connected, and nothing is written (recording transport: no write after `Ready`).
- **An abandoned load releases.** A ride loaded but unstarted, with no input, is discarded at `T_abandon` = 10 min
  (links released, phase `cold`). Input at 9 min restarts the timer.
- **Sleep discards an unstarted ride.** `Release(Sleep)` with a loaded, unstarted ride discards it and releases its
  links. With a started ride, the ride and its links are untouched.
- **`Likely` during a ride warms nothing.** With a ride loaded or active and the strap not linked, `Likely` from any
  view starts no attempt (connect count unchanged).
- **Scan cap.** With the trainer never advertising and intent `Likely` for 10 min, the scan is continuous for
  `SCAN_CONTINUOUS`, then on for `RESOLVE_SCAN` in every `SCAN_PERIOD`. It stops on `Left` / cool-down. An
  advertisement in a window starts the attempt.
- **Quit while warm.** `Core::shutdown` with both devices `warm`, and again with one still `connecting`: both are
  disconnected, the write log has nothing after `Ready`, and shutdown returns within 3 s even when one disconnect
  hangs (bounded by `DISCONNECT_TIMEOUT`).
- **Nothing is written while warm.** A recording fake transport under the real FE-C driver is held `warm` for 10 min
  of virtual time. Its write log holds only the connect's page 55 and its page-70 requests (for page 71, §6.1.1, and for page 54). The first
  control page is the session's first `SetMode`. At core level, no `TrainerCommand` reaches the control channel
  before the handover.
- **Handover.** The engine's following machine activates on the handed-over `Ready` link without a new `Link` event.
  A link lost while warm makes the load connect cold. A ride's end leaves the phase `cold`, never `warm`. A full
  event channel never faults a warm link.

#### 5.1.9 Alternatives, consequences, limits

| Alternative | Why rejected |
|---|---|
| Connect at launch and hold while the app is open (the old §5 text) | Holds the NEO's only slot and the strap's battery for hours, and blocks other apps and check 10 |
| No speculation: only a parallel connect with handle reuse at "Ride this" | Still an estimated 1–3 s, plus a scan when the lookup fails, so not under 1 s; the owner asked for speculative connect |
| Warm with a GATT connection only, handshake at `ride_load` | Leaves up to about 2.5 s on the start path, and a "ready" chip that may name the wrong or a silent unit (§5.1.2) |
| Write page 48 at 0 % while warm | Makes warm a controlled state, and protects nothing (§5.1.3) |
| Hand a ride's links back to the keeper after the ride ends | Two owners across the §7.9 end and release machinery; "released means disconnected" is relied on by pairing and quit |
| Release at once on `Background` (round 1 of this amendment) | Every quick switch to another app would cost a reconnect; replaced by the 60 s grace (architect decision) |
| An unbounded scan while a device is `not_found` | Hours of radio time for a NEO held by another app; replaced by the scan cap (§5.1.2) |

**Consequences.** A warm "Ride this" does no Bluetooth work. A cold one costs one `CONNECT_TIMEOUT` at worst, not
two. Before a ride, crank holds the NEO only in these cases: while it is frontmost on a ride-likely view, within 5 min of
one, for up to 60 s after going to the background, or with a loaded, unstarted ride until `T_abandon` (10 min
without Start or rider input) discards it. The core gains a
second owner of links before a ride, with a one-way handover. The UI must report intent faithfully: an intent it
fails to send costs latency (no warm-up) or the slot (no release), never safety, because nothing is written while
warm.

**Known limits.**

- The first warm-up after launch scans (#206-3), and later ones may too: handle reuse is an assumption (§5.1.2).
- Another app waits up to 60 s for the NEO after crank goes to the background, unless the rider uses "Release
  trainer" or hides crank.
- A loaded but unstarted ride holds the NEO whatever the focus, including while crank is hidden or in the
  background, until 10 min pass without Start or rider input (`T_abandon`): active use of the Ready sheet holds it for
  as long as that use continues. It is released on Cancel, on `T_abandon`, on sleep or on quit.
- A Ready sheet over a failed load holds the keeper's links without input, until crank is hidden, goes to the
  background or the Mac sleeps. Leaving the sheet does not release them at once: it starts `T_cool` (§5.1.3).
- A device that returns is seen within about 34 s under the scan cap, or at once with Retry.
- Until #314, "held by another app" cannot be told from "off".
- A strap missing at load stays missing for that ride (#450).
- A disconnect that timed out may leave a peripheral connected (#335).
- The sleep observer is macOS only (#41).

## 6. Decision: reconnection and dropout in a running workout

- **Detection:** a btleplug `DeviceDisconnected` event, or no trainer sample for 8 ticks (2.0 s at 4 Hz),
  marks the trainer `Lost`, which deactivates the trainer-following machine (§4.4.1, `unknown`). The engine enters `paused(trainer_lost)` (ADR-0001 §5): from the detecting tick
  workout time and the block timer freeze while session time continues; the record gets `null` (no
  interpolation). The ≤ 2 s detection window before that stays workout time with `null` record values
  (ADR-0001 §5).
- **Reconnect loop** (driver task, active while a ride is loaded or the ride view is open): connect to the
  known peripheral, backoff 0.5 s, 1 s, 2 s, 4 s, then every 5 s, until the rider ends the ride or releases
  the trainer. Each attempt is logged; the UI shows "reconnecting (attempt n)".
- **On reconnect**, in this order: (1) the driver re-subscribes `fec2`, re-sends page 55 and re-checks page
  54, then emits `Link(Ready)`; (2) on `Ready` the engine issues `SetMode` with the current mode (in ERG via
  the soft start of §7, because the trainer may have been in its standalone mode while disconnected,
  measured in HIL check 11); this `SetMode` makes the following machine active again (`Activate`, §4.4.1), and
  observations before it are ignored; (3) the ride resumes when cadence > 0 (ADR-0001 §5). Until the first pedalling sample the re-issued mode is `Erg { target_w: 0 }`, then the soft start of §7.5 runs from the current 3 s power (#231). (Amendment #801, §6.1, accepted 2026-12-04: the engine first observes the trainer's state and resumes from it when it shows the ERG target held under a pedalling rider; otherwise this step applies unchanged.) The driver never re-sends
  a control mode on its own, so there is exactly one owner of control state.
- **Implementation (#147):** `crank_ble::Reconnecting` / `ReconnectingHr` wrap any driver and keep the
  consumer's channels across losses. The first connect is not retried (its error reaches the UI). The
  link may be held before a ride (the link keeper, §5.1), but the backoff loop is enabled only while a ride is
  active: the supervisors take an explicit `RideGate` input (wiring from engine/core: #208). Outside a
  ride a loss is surfaced (`Link(Lost)`, stream ends) and normal rediscovery reconnects when the device
  is seen again; a gate that goes inactive during backoff stops the loop. While active, each attempt
  waits `backoff(n)` (0.5, 1, 2, 4 s, then 5 s) on the injected clock, emits
  `TrainerEvent::Reconnecting { attempt }`, and calls the inner `connect` with the original rider
  config. The loop also ends on `Disconnect` or when the link is dropped. Commands sent while
  disconnected are discarded, never replayed. A unit that merely shares the advertised name is rejected
  by `Pairing::verify` after connecting (serial and model, §5). A `device` row is one (peripheral, role)
  pairing, unique per `(platform_id, kind)`: one peripheral may be both trainer and strap.
- **HR strap dropout:** same reconnect loop; the ride does not pause; HR metrics are `null`; HR-dependent
  blocks and judge features behave as in ADR-0001 §5.
- **Packet loss without disconnect:** handled by accumulated power (§5); single missing pages are not a
  dropout.

### 6.1 Amendment (#801): observed resume after a link drop. Status: accepted (owner, 2026-12-04)

*Amends §6 "On reconnect" step 2, §7.5's reset rule for a loss and §7.10.3 for the engagement after one. The engine
part (steps 3–4 of the sequence below) waits for HIL check 11d, which decides the assumptions marked **[11d]**.*

*Owner's rulings (2026-12-04, PR #802):*
- *"Approve, merge": this section is accepted as the design. The engine part still waits for check 11d, as above.*
- *"Hold up to 8 s": the §6.1.4 silence hold (the last command kept for at most `release_after_s`, ≤ 8 s, after the
  last sample) is accepted as written.*

**Why.** Today every link transition and every 8-tick silence resets the engagement: `Erg { 0 }` until a pedalling
sample, then the §7.10.3 engagement from the 3 s power (about 8 s to 137 W). The reason is §6's "the trainer may
have been in its standalone mode while disconnected" (FM-START-02 at ~0 rpm, FM-RAMP-02 stale origin). It is
written for the worst case, and nothing observes which case a reconnect is in.

*Evidence (rider logs, summarised).* On 2026-11-27 a BLE drop about 27 s into a ride reconnected at attempt 1 (the
log shows the attempt but not its success, #799); the ride then ran on for 75 min. On 2026-12-03 a ride had no link
loss and no slips. The owner finds the drop-then-soft-start more annoying than continuous ERG would have been. Which
case a BLE-only drop on the NEO is (it keeps the ERG target, or it does not) is **not measured**: check 11b power-cycles
the trainer, check 11a keeps the link. Check 11d (§9, `docs/hil/part-b.md`) measures it.

**Decision.** After a drop, crank first observes what the trainer reports: the page-71 echo of the last control page
it received, and page 25/16 (FE state, power, cadence). It resumes from that state when the report shows the
trainer still holding crank's ERG target under a pedalling rider (the *observed resume*). Otherwise the soft start of
§7.5/§7.10.3 runs unchanged (the *fallback*).

#### 6.1.1 The observe step

- **Connect echo (driver).** The connect sequence of §4.4 becomes: connect → discover → subscribe `fec2` → read DIS
  → **observe** (request page 71, collect page 25) → page 55 → request page 54 → `Link(Ready)`. The request is a
  page-70 request with `times` = 1. It is sent up to 3 times, each waiting `T_echo_wait` = 0.3 s for the reply:
  - a reply arrives within 0.12 s when it arrives at all (#44 Part A, n = 317), so 0.3 s keeps margin;
  - a request is lost independently with p ≈ 7.8 %, so three misses in a row have p ≈ 5×10⁻⁴.

  The observe step ends when it has the echo and at least one page 25, or after 3 × `T_echo_wait` = 0.9 s, whichever
  is first. At check 5's floor of 2 page-25 samples a second, one arrives well inside that bound. The step adds at most
  0.9 s to a reconnect.

  The result is reported once per connect, on the event channel just before `Link(Ready)`, as the new
  `TrainerEvent::ConnectEcho { echo: Option<TrainerObservation>, samples: Vec<TrainerSample> }`:
  - `echo` is the first reply (a `0x4E` copy is ignored), or `None` when none of the three requests was answered. A
    reply that arrives after the step, before `Link(Ready)`, is ignored as well: nothing else on the link requests page
    71 before `Ready`, so it is a late reply to the step's requests and describes the trainer before this connect. It is
    neither the echo nor an `Observed` of the new link (#811);
  - `samples` are the page-25 samples received in the step.

  The driver still decides nothing and writes no control page; it reports. The connect samples only gate the window
  below. They are not trainer samples of the new epoch, and they do not resume the ride (FM-STEADY-03 unchanged).
- **Why before page 54 and page 55.** An unsupported request overwrites page 71's last-page byte (§4.2, #44 Part A).
  Whether a *supported* request (54) does is not established. Requesting page 71 first makes both irrelevant: nothing
  crank sends on the new link precedes the echo. Page 55 is not echoed and leaves byte 1 alone (Part A), but it goes
  after the request anyway, so the order needs no evidence. Check 11d records whether page 54 overwrites byte 1, for
  §4.2.
- **The overwrite by anyone else.** A last-page byte that is not 49 (another central's request or control page during
  the gap, or the NEO's power-on state `0x30` with echo `FF FF FF 00`) gives `NotControl` or another page. It fails
  P1 below, which means the fallback. Status `NotSupported`, `Fail`, `Rejected`, `Pending` and `Other` fail it too.
- **Telemetry.** `TrainerSample` gains `fe_state: Option<FeState>` (page 16 and page 25 byte 7 high nibble; already
  decoded raw by `crank-fec`). It feeds P2 only.
- **The observe window (engine).** On the disconnect path it opens on the applied `Ready`, but **only** when the
  connect samples are not empty and every one of them passes P2 and P3. Otherwise there is no window: the engine
  sends `Erg { 0 }` on the `Ready` tick, as today. On the silence path it opens on the first returning page 25
  (§6.1.4). While it is open the engine sends **no** `SetMode`, not even `Erg { 0 }`. It closes:
  - with the fallback at once on the first sample that fails P2 or P3;
  - with a decision when it has 3 page-25 samples spanning ≥ 1 s (one sample or a burst never decides, as in §4.4.1);
  - with the fallback when it reaches `T_observe` = 8 ticks (2 s, `LOSS_TICKS`) without that.

  The window never adds torque. During it the trainer does exactly what it did during the gap. Any sample showing the
  rider below the re-engage cadence ends it at once with today's `Erg { 0 }`.
- **What it postpones, against today.** Today `Erg { 0 }` goes out on the `Ready` tick of every reconnect.
  - *Without pedalling evidence* (no connect samples, or one that fails P2 or P3), it still goes out on that tick. `Ready`
    itself comes at most 0.9 s later, because of the observe step. In those 0.9 s the trainer stays in the state it
    held throughout the gap, and the engine has no write path before `Ready` (pages 55 and 54 precede it today too).
  - *With pedalling evidence* (every connect sample passes P2 and P3) the window can hold `Erg { 0 }` back by up to
    `T_observe` (2 s) more. That is only while every sample shows the rider at or above the re-engage cadence: a rider §7.4 already keeps under ERG, so
    nothing the window holds back is a torque on a slow or still rider.

  FMEA FM-STEADY-29 records both.
- **"SetMode on every Ready", reconciled.** It still holds: the first control write of the epoch is the engine's
  `SetMode`, and it makes the following machine active (`Activate`, §4.4.1). The window only delays it, by at most
  2 s, and only with pedalling evidence (above). On the observed resume that `SetMode` is `Erg { T_echo }`, the value the trainer reports it holds. Re-sending
  an unchanged page 49 is the keep-alive of §4.4 (idempotent, class "none" in §4.4.1's table), so it is no change at
  the trainer. On the fallback it is `Erg { 0 }`, as today.

#### 6.1.2 The resume predicate and the resumed state

The engine evaluates the predicate once, when the window closes with a decision. It resumes only if every clause
holds:

| # | Clause | Why |
|---|---|---|
| P0 | **Eligible.** At the loss, an ERG block was current, the last mode sent was `Erg { w > 0 }`, no §7.4 release and no user pause was in force, and no transition after the loss has made a non-ERG block current. The gap (last page 25 before the loss to the first page 25 of the new epoch) is ≤ `T_gap_max` **[11d]** | Only an engaged ERG can be resumed; every other state keeps its own rule (§7.4, §7.5, §7.9) |
| P1 | **Echo.** The connect echo (silence path: the first page-71 reply in the window) names page 49 with status `Pass`, and its value on the 0.25 W grid equals a target the engine sent no earlier than the last `Delivered` page 49 before the loss | That is the set of values the trainer can hold: the last delivered one, or a newer one that reached the NEO while its acknowledgement was lost with the link |
| P2 | **FE state.** Every page 16/25 in the window reports `IN_USE` | A trainer that reset or fell asleep reports `READY` or `ASLEEP` |
| P3 | **Cadence.** Every page 25 in the window has cadence ≥ `reengage_rpm` (`ErgTuning`, default 45 rpm) | The cadence at which §7.4 already judges ERG safe to re-apply; below it the spiral of §7.4/§7.5 applies |
| P4 | **Power.** ≥ 80 % of the window's page-25 power values are within ±max(10 %, 10 W) of `T_echo` **[11d]** | A band defined here, and the clause that carries the safety argument (below), not the echo. The share and the ±10 % are check 9's "followed" rule (≥ 80 % within ±10 %, `docs/hil/part-b.md`), which judges a trainer holding ERG from page 25 alone. The 10 W floor is new: below 100 W, ±10 % is narrower than the spread of single page-25 values, and 10 W is well under the 25 W that §7.10.4 allows the first second of an engagement. Check 11d may narrow the band, never widen it without an amendment |

**The resumed state.** The easer restarts at `(y, v, a) = (T_echo, 0, 0)`, clamped to `[0, M]` like every origin
(§7.10.3), and plans to the line in force by §7.10.2. There is no `Erg { 0 }` hold and no soft start: the 3 s window,
flow start and origin of §7.5 stay reset, and none is needed. The line has not moved during the gap (workout time and
the block timer froze in `paused(trainer_lost)`, §6). The ride resumes as §6 step 3 says: mode re-applied, cadence > 0.

- **An ease in flight at the drop.** It continues from `T_echo` at rest. `v` and `a` are not restored from before the
  loss: pre-loss state is never carried across an epoch (§7.5), and `(T_echo, 0, 0)` is the trainer's own state, a
  target held at zero rate for the whole gap. The cost is at most one extra ease corner, within the rider's rates.
- **An engagement (soft start) in flight at the drop.** It is not restarted from 0 W. `T_echo` is a point on it, and
  its completion rule (§7.10.3: on the line) is unchanged.
- **Classes and settle.** The observed resume is not an engagement (§7.8 c) and not a `Transition`. The command is
  on the line, or eases to it, and every tick off the line is settle (§7.10.5). The paused seconds were excluded
  already.
- **Following.** `Activate` at that `SetMode` starts every component `unverified` (C1). The first agreeing polls
  verify within 2 s (guarantee 4). Nothing in §4.4.1 changes.

**Safety argument.** With P3 and P4, the rider is pedalling at or above the re-engage cadence and already producing
`T_echo` within ±10 %. Writing `Erg { T_echo }` is then:
- no change at all when the trainer holds ERG at `T_echo` (the case P1 and P2 describe);
- in the worst case (the echo is stale, below), a torque change of at most 10 % of `T_echo` (10 W at low targets) at a
  cadence the release rule already accepts.

That is smaller than the first second of the soft start it replaces at higher targets, and it is never a target on a
still or slow rider. The echo (P1) and FE state (P2) are corroboration. They exclude the common fallback cases (power
cycle, another central) early, but the bound does not rest on them.

*Alternatives rejected.*
- **Resume from the echo alone.** A stale echo (the NEO in a standalone mode while byte 1 still names our page 49) would
  then apply a full target step.
- **Resume from pre-loss state `(y, v, a)`.** That is pre-loss power by another name (§7.5).
- **Resume at the measured 3 s power.** Correct only in the stale case. In the expected case it writes a wobble below
  a target the trainer already holds.
- **A driver-side resume.** The driver never chooses a mode (§4.4); one owner of control state.

#### 6.1.3 The fallback, and the FMEA

Any failed clause, a closed window without a decision, or a `ConnectEcho` with `echo: None` gives the fallback: the engine sends
`Erg { 0 }` until the first pedalling sample of the epoch, then the §7.10.3 engagement from the 3 s power. This is
today's text, word for word. Every existing row holds:
- **FM-START-02** (ride start: no trainer loss, so P0 fails);
- **FM-RAMP-01, FM-STEADY-01** (reconnect: the fallback is their trace; the observed path is the new rows);
- **FM-RAMP-02** (no pre-loss value is an origin: `T_echo` is a report of the new epoch);
- **FM-STEADY-03** (resume still needs `Ready`, the re-applied mode and a fresh pedalling sample);
- **FM-PAUSE-04** (an unpowered NEO that shut down reports its power-on echo `0x30` and `READY`: P1 and P2 fail).

When this is implemented, the fault plans of FM-RAMP-01 and FM-STEADY-01 name a sim dropout whose reconnect fails the
predicate (`SimFault::Dropout` with a power-on echo). Their wanted traces stay as they are.

New rows (`fmea.toml`, status `missing`, #801):
- **FM-STEADY-28** (S1). Observed resume on a stale echo: page 71 still names our page 49, but the trainer is not in
  ERG. Mitigation: P4 bounds the change to 10 % of the target at a cadence ≥ `reengage_rpm`. Check 11d measures
  whether the NEO ever does this.
- **FM-STEADY-29** (S1). Observed resume on a rider who slowed or stopped during the gap. Mitigation: P3 on every
  window sample, and the window ends at once, with `Erg { 0 }`, on the first slow sample.
- **FM-STEADY-30** (S1). Silence hold (§6.1.4) on a rider who stopped while page 25 was silent. Mitigation: the hold
  ends at `release_after_s` after the last sample, the exposure §7.4 already accepts for an unseen cadence.

#### 6.1.4 Silence-only epochs

A silence (8 ticks without page 25, link still `Ready`) differs from a disconnect in one way: the engine can still
write. Today it uses that to write `Erg { 0 }` at once, and that write, not the return, is what the rider feels.

**Decision: the silence hold.** On the silence tick the ride pauses (`paused(trainer_lost)`, §6 unchanged), and the
engine **keeps the last command**. It sends no new `SetMode`; the writer's keep-alive and the 1 s page-71 poll go on,
and the following machine stays active.
- **When the hold ends.** It ends `release_after_s` (`ErgTuning`, default 5 s, at most 8 s) after the last page-25
  sample, whether or not the release is enabled. What the engine sends then:
  - *with the release off*, what it does today on the silence tick: the reset of §7.5 and `Erg { 0 }`;
  - *with the release on*, the §7.4 release, which fires on that same tick (the held command is a target > 0, and no
    cadence counts as 0): `Resistance { pct: 0 }`, with the release in force as §7.4 defines it.

  Either way the return is the fallback: P0 fails on a release, and P1 fails on a 0 W echo.
- **A dwell shorter than the silence.** `release_after_s` may be as low as 1 s, below the 2 s (`LOSS_TICKS`) after
  which a silence is detected. The hold has then already ended when the silence tick fires, so there is no hold. With
  the release on, it has released at `release_after_s` as today (no cadence counts as 0). With it off, the silence
  tick sends `Erg { 0 }` as today.
- **Samples return within the hold.** The window opens on the first returning page 25, and the predicate is judged
  with the first page-71 reply in the window as its echo. No reply within `T_observe` means the fallback.
  - On this path P1 is no evidence. Through the hold the writer's keep-alive re-sends our own page 49, so the echo names
    it whatever the trainer did. P1 then only excludes a foreign control page.
  - The decision rests on P2 (FE state), P3 (cadence) and P4 (power within the band of the target the keep-alive held),
    which are the safety argument of §6.1.2 anyway, and on the hold's bound for the time without samples.

*Why this is safe.* With no samples, cadence counts as 0 (§7.4). A rider at 0 rpm is held under ERG for
`release_after_s` before the release, by the rule the owner accepted in #589, bounded at 8 s by `ErgTuning::BOUNDS`.
The hold applies that bound to the unseen cadence of a silence, and never exceeds it, even with the release off: that
switch is the rider's choice about cadence dips they can see, not about blind holding. The engagement rule for the
return is the same predicate as for a disconnect.

*Alternative rejected:* a silence keeps today's `Erg { 0 }` at once. That is safe, but it is exactly the drop the
owner feels, on the one path where the engine still has control.

*Not evidenced:* no ride so far has logged a silence epoch (the 2026-11-27 loss was a disconnect). The log line below
counts both paths.

#### 6.1.5 Logging, record and ride view

- **Driver** (#799): `trainer reconnected` (info) with `attempt` and `gap_ms`, and the connect echo (page, status,
  value, sequence, or `none`) at debug.
- **Engine.** One `trainer resume` (info) per window, with these fields:
  - `cause` (`disconnect` | `silence`);
  - `gap_ms`;
  - `path` (`observed` | `soft_start`);
  - `reason`: the first failed clause (`not_eligible`, `gap_too_long`, `no_echo`, `echo_not_erg`, `echo_status`,
    `echo_mismatch`, `fe_state`, `cadence`, `power`, `too_few_samples`, `hold_expired`), or none;
  - `echo_w`, the sample count, mean power and lowest cadence.
- **Record.** A new per-second metric `resume`, set on the first riding second after a trainer-lost pause: 1 for an
  observed resume, 2 for the fallback; NaN elsewhere. It is a record version bump under ADR-0009 §2.3.2 rules. The gap
  itself is already in the record as the paused, null seconds.
- **Ride view.**
  - `RideStatus.trainerResume` (`{ path, gapS, reason }`), set for 5 s after the decision. The status line reads
    "Trainer back after 3.2 s, ERG resumed at 200 W" or "Trainer back after 3.2 s, soft start (cadence below
    45 rpm)", with `reason` in words.
  - The power chart marks the `resume` second on the trace.

#### 6.1.6 HIL check 11d, and what it decides

Check 11d (`docs/hil/part-b.md`, runbook section in `part-b-runbook.md`) drops only the BLE link while the rider
pedals in ERG. The host's Bluetooth goes off for g = 2, 5, 15 and 40 s (`blueutil`, so the gap is timed by the
harness). The rider keeps 90 rpm at 150 W throughout. After each reconnect the harness runs the observe step of
§6.1.1 itself and records, before any write:
- the echo (page, status, value, sequence);
- the FE state and target-limit codes;
- power and cadence for 3 s;
- the predicate's verdict, and the clause that failed;
- whether a page-54 request overwrites page 71's last-page byte.

The rider answers whether the resistance held through the drop. Two runs of the four gaps.

What the result decides:
- **Confirms**, for gap g: in both runs the echo is page 49 at 150 W with `Pass`, FE state `IN_USE`, P4 holds, and the
  rider answers `held`.
  - `T_gap_max` is the largest g confirmed together with every smaller g, measured as P0 defines the gap. So a
    result that is not monotone (2 s fails, 5 s holds) gives a `T_gap_max` below the smallest failing g. If 2 s
    fails, there is no `T_gap_max`, and the observed resume does not ship.
  - A g counts as confirmed only when **both** runs confirm it. Where the runs disagree, g is not confirmed. A third
    run of that g may be asked; it confirms g only if it confirms and the disagreement has a cause in the capture
    (e.g. an `unsure` answer, or a reconnect that never came).
  - P4's band is kept, or narrowed to what the captures show plus margin.
- **Refutes the premise:** no echo, the power-on echo `0x30`, or `READY` after every gap. The NEO resets its control on
  a BLE-only drop, so the observed resume would never fire on this trainer. This amendment is then withdrawn, and
  §6's text stays.
- **Shows a stale echo:** page 49 at 150 W echoed, while P2 or P4 fails or the rider answers `dropped`. The echo is
  not evidence on the NEO. FM-STEADY-28 is real, and the predicate keeps P4 as its safety clause; the section is
  amended with the numbers before step 3.

#### 6.1.7 Implementation sequence (tracked on #801; sub-issues filed by the architect on acceptance)

1. `crank-fec`/`crank-devices`/`crank-ble`: `fe_state` on `TrainerSample`, `ConnectEcho`, and the connect sequence of
   §6.1.1. Driver tests: the order of writes, three requests at most, `None` after three misses, no control page
   before `Ready`.
2. `hil_fec check11d` and its analysis, then the owner's run, with the result in `docs/hil/<date>-fec.md`.
3. After 2: the engine's observe window, predicate, silence hold, resumed state and `trainer resume` log. FM-STEADY-28
   to 30 become guarded, and the fault plans of FM-RAMP-01 and FM-STEADY-01 are updated. Engine tests:
   - each clause failing alone gives the fallback;
   - no `SetMode` while the window is open;
   - a slow sample ends the window at once;
   - the silence hold ends at `release_after_s`;
   - golden traces for both paths.
4. The record metric `resume`, `trainerResume`, and the ride view.

## 7. Decision: ERG behaviour (from first principles)

Physics: P = τ·ω. In ERG the trainer holds power by setting brake torque τ = P/ω. If cadence falls, torque
rises; higher torque makes the pedals harder to turn, so cadence falls further, until the rider stalls
(the "spiral"). In the other direction a cadence surge lowers torque, so ERG feels "soft" right after a
step-down. Changing the target in a step forces an instantaneous torque change at constant cadence. The
policy below lives in `crank-engine::erg`, so it applies to every driver and is tested with `SimTrainer`.

1. **Controlled target** = block target × (1 + manual offset + coach change), rounded to 1 W, clamped to
   `[0, caps.max_target_w]` with the clamp shown as a validation warning in the editor (compile time) and a
   status flag in the ride. The controlled target is never smoothed and never derived from measured power.
   (Amended 2026-11-11, #585: what is *sent* is the **commanded** target, the controlled target eased by §7.10;
   the controlled target itself stays as stated here and is what compliance compares against.)
2. **Steps:** the new target is sent on the block-boundary tick (coalescing in the `control` slot,
   §4.4, means the newest mode always wins). ~~Smoothing a step is the trainer's job~~ superseded by §7.10 (#585):
   the controlled target changes on that tick and the commanded target eases towards it from that tick. The trainer's
   response time (t90 for 100→150→250→100 W) is measured in HIL check 6. A "lead" (send the next target L
   seconds early) defaults to 0 and is set to the measured trainer latency only by an ADR amendment
   backed by the HIL numbers.
3. **Ramp targets** (`ramp a-b%`): ~~updated every 1 s (4 ticks) along the line~~ evaluated on every tick along the
   line (amended 2026-11-11, #585, §7.10: the eased command follows a ramp exactly only on a continuous line), 1 W
   resolution; never more than one control write per tick (§4.4).
4. **Low-cadence release (spiral guard):** in ERG, cadence < 40 rpm for 2 s with target > 0 → switch to
   `Resistance { pct: 0 }` and show "ERG released, spin up". When cadence ≥ 60 rpm for 2 s → re-engage ERG
   with a soft start: the target ramps from the current 3 s power to the block target ~~over 5 s (1 Hz
   updates)~~ (amended 2026-11-11, #585: by the §7.10 engagement, §7.10.3). The block timer keeps running (the rider is still riding). Released seconds are excluded
   from compliance. "Cadence ≥ 60 rpm for 2 s" is judged on the held cadence (ADR-0001 §5: a trainer value is
   usable for its tick and the next 4), so four real samples and four silent ticks satisfy it (architect ruling,
   #250 round 2). Thresholds are initial values checked in HIL check 9.
   **Amendment 2026-11-09 (#589): gentler defaults, and the thresholds are rider tuning.** The four numbers
   and an on/off switch are `ErgTuning` (ADR-0001 §7.2): `release_enabled`, `release_rpm`, `release_after_s`,
   `reengage_rpm`, `reengage_after_s`. The rule above is unchanged in form; its **defaults** become:
   release when cadence < **30 rpm** for **5 s** with a target > 0; re-engage when cadence ≥ **45 rpm** for
   **1.5 s**, then the soft start (§7.5; its ramp is now the eased engagement of §7.10.3, #585). `release_enabled` defaults to on.
   *Evidence (the owner's ride of 2026-11-09, #589).* Six cadence dips to 0 rpm for 1–3 s in the recovery
   blocks (137 W), the flywheel keeping 12–13 km/h: saddle readjustments, no Bluetooth loss. Each released
   ERG under the old 40 rpm / 2 s rule; re-engaging needed ≥ 60 rpm for 2 s plus the 5 s soft start, so power
   sat at 0–60 W for 5–18 s. Once the rider came back at 58–60 rpm, just under 60, and ERG stayed released
   for ~17 s. The release was too eager, and the re-engage cadence sat above this rider's recovery cadence.
   *Why these values.* A readjustment is up to ~3 s at 0 rpm plus well under 1 s on each side of it below
   30 rpm (cadence fell from ~70 to 0 within 1 s): about 4 s, inside the 5 s dwell, so it never releases. A
   rider back at a recovery cadence (the owner's 58–60 rpm) is above 45 rpm, so a release that did happen is
   left. The 15 rpm gap between 30 and 45 keeps hysteresis. 1.5 s (6 ticks) is longer than one held sample (5
   ticks), so re-engaging needs at least two trainer samples at ≥ 45 rpm, never one stray value.
   *Safety argument.* A held ERG target on a rider who stops is a torque τ = P/ω that rises without limit as
   cadence falls: a rider who stopped for good and pushes off again from a standing crank meets the full
   target at near-zero cadence (the §7.5 low-cadence hazard), and a rider fading under load is pushed further
   into the spiral. The release exists for both. With the new defaults a real stop (cadence 0, or no cadence,
   which counts as 0) still releases, 5 s after cadence fell below 30 rpm instead of 2 s after it fell below
   40: a rider who has stopped for good gets 0 % resistance after 5 s, before a dismount or a deliberate
   restart. A restart inside those 5 s is the readjustment case, and the evidence shows it on a moving
   flywheel at the rider's normal cadence. The cost is in the spiral: a fading rider is now held from 40 down
   to 30 rpm and then for 5 s instead of 2. That is accepted on the owner's judgement that the NEO's ERG is
   not harsh, and the bounds keep it limited: `release_rpm` 20–50, `release_after_s` 1–8 s (so no tuning holds
   a stopped rider under ERG for more than 8 s), `reengage_rpm` 30–90 and above `release_rpm`,
   `reengage_after_s` 1.5–5 s; durations on the 0.25 s tick grid (`ErgTuning::BOUNDS`, `Tuning::validate`).
   Every in-bounds tuning with the release on releases a sustained stop (a property test). With
   `release_enabled = false` the release never happens: that is the rider's explicit choice, and the rider's
   pause (DESIGN §5.2) and the ride end (§7.9) still command `Resistance { pct: 0 }`.
   HIL Part B's copies of the old values (`hil_fec` `RELEASE_WAIT`, `STALL_FLOOR_RPM`) move to the recorded
   tuning in #593.
5. **Soft start** is also used when ERG is (re-)engaged after a reconnect or after leaving `free`/`sim`.
   **Amended 2026-11-11 (#585):** the ramp is the §7.10 easer (Ruckig) started at the origin (§7.10.3); the "five 1 Hz
   steps" and "over 5 s" below are superseded by it. The hold, origin and reset rules below are unchanged.
   **Ride start and user pause (amendment, #250 / #264, 2026-10-14).** A ride start is treated as a
   reconnect: on the NEO, ERG at the target torque with a stopped flywheel is the low-cadence hazard of §7.4
   (the rider pushes off against the full target at near-zero cadence). So the engine holds `Erg { target_w: 0 }`
   from the first tick until the first sample with cadence > 0, then runs this soft start from the 3 s power.
   A first block that is `free` or `sim` sends no ERG and is unchanged; the soft start is then owed at the
   next ERG block (the paragraph below). A block change inside a running soft start continues the ramp at its progress towards the new target (DESIGN §17.3). Resuming from a **user pause** is the same engagement: while paused the
   engine commands `Resistance { pct: 0 }` (DESIGN §5.2 "Paused (user)": "the trainer is at 0 % resistance"),
   and the resume owes the soft start with the 0 W hold until cadence. A release in force at the pause
   stays in force after the resume until §7.4 leaves it (its re-engage criterion). Stopped pedalling (auto-pause, ADR-0001 §5)
   needs nothing of its own: it changes no command, and the §7.4 release commands `Resistance { pct: 0 }`
   once its dwell has passed. (Amended 2026-11-09, #589: with the 5 s default dwell the 3 s auto-pause comes
   first and the release follows during the pause; under the old 2 s dwell the release came first.)
   **Origin and 0 W (amendment, #231).** The origin is the 3 s power (12 ticks, pruned by tick time, so
   nothing older than 3 s counts) at the tick the first trainer sample with cadence > 0 of the new link
   epoch arrives. After `Link(Ready)`, or after a loss detected by silence, until that sample the engine
   re-issues the mode as `Erg { target_w: 0 }`, never the block target: no torque is applied to a rider
   who is not pedalling (§7.4). Once samples flow the ramp runs from that origin to the target in five
   1 Hz steps; it holds its last step while samples are missing and restarts from the then-current 3 s
   power when they return. Pre-loss power is never an origin: all soft-start state (3 s window, flow start,
   origin) is reset on every **applied** link transition and on every 8-tick silence, also one that
   starts while already paused. Every applied transition away from `Ready` (`Lost` or `Connecting`) makes
   the next engagement a soft start, so `Connecting` → `Ready` without a `Lost` is covered. If the new epoch has cadence > 0 but no power value, the
   origin is 0 W (the ramp never jumps to the target).
6. **Trainer target-limit flags** (page 25: speed too low / too high) are shown in the ride status;
   they do not change the target by themselves.
7. **HR-target steps** (`140bpm` in the DSL): the engine steers the ERG target with a bounded integral
   controller: an update every 5 s, at most ±5 W per update, bounded to 40–90 % FTP, frozen while HR is
   `null`.
8. **Shown vs controlled power:** the UI shows filtered power per widget (default `power_3s`); `delta_target`
   uses `power_3s` against the **controlled** target; the ride record stores unfiltered per-second means of
   the source; coach features use their own windows from the knowledge pack. No display filter ever
   feeds control.
   **Compliance** = share of ERG seconds with `power_3s` within ±5 % of the controlled target, excluding
   *settle* seconds. Settle is triggered only by **discontinuities**, never by continuous target updates:
   (a) the first 5 s of each block whose start target differs from the previous block's end target (the
   mock's per-block settle); (b) a manual ± or coach change: 5 s; (c) an ERG (re-)engagement: the soft
   start's 5 s plus 5 s (**amended, #585, 2026-11-11:** each of (a), (b) and (c) runs from its discontinuity or
   engagement until the commanded target is on the plan line, plus 5 s, and every tick off the line is settle, §7.10.5; **amended, #250 / #264, 2026-10-14:** a ride start and a resume from a user pause are
   (re-)engagements, §7.5; the first block has no previous block for (a), but its start is an engagement under (c):
   the 0 W hold, then ~~10 s from the first pedalling sample~~ (amended, #585: the engagement until the command is on
   the line, plus 5 s, §7.10.5) are settle). These are the `Transition` class of §4.4.1, which only settle uses (the
   trainer-following machine ignores the class). Within `ramp` blocks and HR-steered steps the target moves continuously
   (`Continuous`) and is compared second by second with no settle (amended with §7.10, round 5: a ramp within the
   rider's rates is tracked on the line, except for the few ticks of its eased corners, which are settle, at most
   2 s for a 5 W/s ramp at the defaults; so is a ramp steeper than the rider's rate while the command is behind it,
   §7.10.5). Released (§7.4) and paused seconds are
   excluded, and so is every second with a `suspect` or `not_following` tick (§4.4.1). Compliance consumes
   the state machine's output, never command acknowledgements or single replies. Compliance
   is computed only in the engine (#13).
9. **SIM, resistance and free:** `Sim` sends page 50 (wind; defaults: 0.51 kg/m, 0 km/h, drafting 1.0) and
   page 51 (grade from the free-ride/sim control, Crr default 0.004) at ≤ 1 Hz on change; page 55 carries
   rider mass from the athlete profile and bike mass and wheel size from equipment settings. `Free` is
   **sent explicitly** as flat-road SIM (page 50 defaults, page 51 grade 0 %), never as "send nothing": an
   FE-C trainer keeps its last control page, so silence after ERG could leave the ERG target active.
   HIL check 12 (#44) confirms that ERG → `Free` releases the target on the NEO.
   **Ride end (amendment, #266, 2026-10-14; end mode revised 2026-10-14, round 2).** The same reasoning
   applies when the ride ends: after a natural finish, `Stop` or the loss of every handle, the engine sends
   `Resistance { pct: 0 }`, not `Free`: the same single-page mode as the user pause (DESIGN §5.2) and the §7.4
   release, an unambiguous non-torque state that one page-71 echo verifies, independent of HIL check 12.
   (`Free` is the two SIM pages 50 and 51; the trainer is not out of ERG before both are written.) It does so
   before it clears the ride-active signal (`RideGate`). **What the gate waits for:** the signal stays up until
   the driver reports `Delivered { Resistance { 0 }, seq }` for the end mode's own sequence (the mode's only
   page written), the link leaves `Ready` (seen while no ride is running), or 2 s (eight writer ticks) pass,
   whichever is first; a `Delivered` of any other command does not release it, not even one of an earlier,
   equal `Resistance { 0 }` (a pause's, #345): correlation is by sequence, never by value.
   `Delivered { mode }` means every control page of `mode` has been written, for every multi-page mode.
   The end mode is always sent, also when the last command is already `Resistance { pct: 0 }`: that command
   (a pause, a release) may still be queued and unwritten. **A `Load` does not cancel it (amendment, #279,
   2026-10-14):** a previous ride's end mode stays owed across `Load`, `Start` and the unload of a loaded ride;
   the ride-active signal is cleared by that delivery (or by link loss while no ride is running, or by the
   2 s deadline), not by the unload, and the engine awaits it on shutdown. While it is owed, a newly started
   ride sends nothing, so its own engagement rules (§7.5: `Erg { 0 }` until cadence, then the soft start)
   begin only after page 48 has been written and no torque can overtake or coalesce away the end mode.
   Silence at the end would leave the last `Erg { target_w }` applied at 0 rpm.

   **Link loss while a new ride runs (active-ride exception, #288).** A link event that arrives while the
   new ride is running is queued in tick order like any other trainer event and does not settle the owed
   end mode; only the delivery or the 2 s deadline does. That is the safe direction: the signal stays up
   for at most 2 s longer. The behaviour is kept and the text aligned to it.

   **Residual (FM-FIN-02).** If a GATT write stalls for more than 2 s, the deadline releases the
   hold-back and the new ride's first ERG page can replace the still-queued page 48, so 48 is never
   written. The deadline exception allows this: a trainer that stalls this long is not taking writes
   reliably.

   **App quit is a ride end (amendment, #34, 2026-10-28).** The desktop process does not exit on the
   first quit request (Cmd+Q, last window closed): it holds the exit back, calls `Core::shutdown`, which ends
   the loaded ride like `ride_end` (so the engine sends the end mode above) and waits until the devices are
   released, at most 3 s (above the 2 s deadline), then exits. It cannot rely on dropping `Core`: on macOS the
   event loop ends the process without running destructors, so the "loss of every handle" path never runs and
   ERG could stay applied (S1). A trainer that never confirms costs the cap, not a hang.
   **"Released" means disconnected, also for a cancelled connect (#304).** A reconnect supervisor that is
   shut down mid-connect (service discovery, subscribe) disconnects the half-open peripheral, bounded
   (2 s), before it drops its event stream; the driver arms that cleanup before the transport connects,
   and every driver disconnect is bounded, so a hung platform disconnect neither hangs the release nor
   keeps the driver's admission held.
   The bound has a cost, and it bounds the **wait**, not the uncertainty: after a disconnect that timed out
   (`DISCONNECT_TIMEOUT`, 2 s; plus 1 s for the supervisor's wait on a cancelled connect) "released" is
   signalled while the peripheral **may still be connected**, and nothing retries, so it can stay connected
   indefinitely. The visible consequence: the NEO (or the strap) may still show as connected, and another
   central (a phone app) may find it busy, until the peripheral drops the link itself or the process exits
   (process exit releases the radio, which is why the quit path does not wait). Whether our own next
   connect to it works is unverified until hardware (HIL #44). We accept this: a platform disconnect that
   hangs is not something the app can fix, and the alternative is a ride end or a pairing that hangs with
   it. A best-effort re-disconnect at the next connect and at quit is tracked in #335, not done here.
   This holds on every path that drops a link, a ride end the engine cannot carry out (#331) included: the
   end mode that path sends itself comes before the link is dropped, and the disconnect after it is bounded
   in the same way.
   After the 2 s our own admission lock is free (no `AlreadyConnected` from us); the outcome of a subsequent
   connect is up to btleplug/CoreBluetooth, and a failure surfaces as `ConnectFailed`.
   **A ride end the engine cannot carry out (#331).** `ride_end` bounds its `Stop` (1 s, below the 3 s
   quit cap; the replacing `ride_load` and `discard` too). **Threading (#344):** the application runs each
   ride's engine on its own OS thread with its own current-thread tokio runtime (`EngineHost::Thread`,
   `crates/crank-core/src/core.rs`), so
   an engine blocked in synchronous code (a store write) holds only that thread: the core's runtime, its
   workers and its timer, on which every deadline below runs, stay free. (On the core's runtime a blocked
   engine held a worker and with it the timer: the deadlines did not fire, End took as long as the stall.)
   The in-runtime host (`EngineHost::Task`) is for tests on paused time only. Recorder writes stay on the
   engine's thread; the core's own store call below runs on the blocking pool. An engine that does not
   answer, or whose task is gone, is ended by force, in this order. (1) The engine is **cut off**: the
   relays between the drivers and the engine stop passing events to it, and its ride-active signal is
   ignored from then on, and the trainer's **command gate** drops its commands (below). (2) **The end mode is
   the core's**: it has its own sender through that gate, independent of the engine, and sends `Resistance{0}`
   itself, with a sequence of its own, waiting for the `Delivered` of that sequence for at
   most 500 ms (about two writer ticks; with the 1 s `Stop` bound, the abort and the record close it keeps a
   forced end at about 2.25 s worst case, inside the quit cap), before the link is dropped; a driver that
   returns on a closed control channel writes no end mode itself. (3) **The core releases the devices**
   through what it owns, not by dropping the engine's links (which an engine wedged on its thread still
   holds): both relays stop and close the drivers' event streams (a closed stream makes the trainer's
   driver return and the strap's disconnect), and the trainer is sent `Disconnect` on the core's control
   sender. (4) The engine is aborted (a task is aborted; a thread is signalled and drops the engine at its
   next await) and given 250 ms to end; an engine blocked in synchronous code cannot be interrupted and is
   detached, never awaited. (5) The ride's record is closed as **aborted** (the seconds persisted so far
   are kept, there is no summary, as for a ride closed by crash recovery), on the blocking pool and waited
   for at most 500 ms; if the engine finished the ride after all (a late `Stop`), that record wins and the
   end is reported as an ordinary one. (6) The ride-active signal is cleared, **if it is still this ride's**:
   the signal (the command gate and `active`) is one per core and belongs to the engine built last, which takes
   it over before its `Load` raises it (the check and the clear hold the same lock); a forced end that runs late (an End and a replacing
   load both force the same stuck ride, and the load's finishes first and builds the newer ride) clears neither
   the newer ride's signal nor its last-end record (`Core::clear_signal`, `signal_of`, #370). A load that
   builds no session (its `Load` unanswered or refused, or the load cancelled meanwhile) cuts its engine off and
   gives the claim back, clearing the signal (`SignalClaim`). So no load, failed or not, leaves it up. The
   engine sets the signal only while it is not cut off **and** its ride owns the signal (`ride_activity`, under
   both locks), so an engine that was reaped without a forced end (it dropped the signal itself) and is still
   ending, or detached, cannot drop or raise a newer ride's signal (#392). Nor can it raise the signal before a
   newer claim: the reaper's reap (not forced) clears the signal for its ride as it takes the session out, under
   the same lock, and from then on that ride's engine cannot set it (`Core::reap`, `SignalOwner`, #399), so P2
   after a normal End does not rest on the engine never calling `set_active(true)` again. That reap does not cut
   the engine off, which would drop the engine's own end mode still queued in the command gate. `settle`'s forced reap (an engine that
   answered `Stop` but never dropped the signal within `REAP_TIMEOUT`) clears the signal the same way, and cuts
   the engine off before it reaps, as a forced end does, so an engine it detaches cannot raise the signal after the
   clear (#392). One way remains for it to stay up with no ride loaded: a forced end or `settle`'s forced reap
   whose future is dropped between its `reap` and its clear. In the app only `shutdown` drops it (its cap is a
   `timeout` on the end), and the process exits right after; the Tauri commands run to completion. The next
   load's claim takes the signal over from it. A `settle` dropped between its cut-off and its `reap` leaves the
   ride loaded, its engine cut off and the signal up: the signal still has its owner, a loaded ride, so no load is
   needed to clear it, and the next End or load settles that ride again (its engine can no longer drop the signal, so
   that `settle` reaps it by force after `REAP_TIMEOUT` and clears it, #399). The drivers' release is
   awaited (`RELEASE_TIMEOUT`, 3 s, `core.rs`), and a new ride can be loaded at once. A detached engine that wakes later changes
   nothing: its record writes are refused by the store (`ride is not live`), so the ride stays aborted, and
   its ride-active signal no longer reaches the core, so the next ride's is not touched. **The command gate
   (#345):** the engine's control sender does not reach the driver directly but through a relay the core
   owns; from the cut-off on, every engine command (one sent after it, or one queued before it and not yet
   forwarded, or one waiting on a full driver channel) is dropped and logged with the ride id, never
   forwarded (`Takeover` and the command relay `gate_commands`, `core.rs`), while the core's own sender is never blocked. One task forwards both senders and reads the
   cut-off after taking each engine command, and the core raises the cut-off before it sends: nothing of the
   engine's can follow the core's end mode. A stale `Delivered` of an earlier `Resistance{0}` does not confirm
   the core's (sequence correlation, above). The residual is FM-FIN-02's stalled
   write: if the trainer does not take the end mode within the 500 ms the core gives up on it and the link
   is dropped. `ride_end` reports `{rideId, forced}` (`RideEnded`, `crates/crank-core/src/dto.rs`; `forced` is true
   when the core closed the record without the engine's `Stop` confirming; if a late `Stop` finishes the record
   first, the core has taken over but reports `forced: false`, `core.rs` `end_ride` / `force_end`; a repeat End
   after a forced end answers `forced: true` again from `last_forced`); the id is returned either way. **The UI keys
   the forced-end note on `forced`, never on the recorded outcome (#346):** an `aborted` record is also what crash
   recovery writes, and a late `Stop` that finishes the ride after all is reported `forced: false`. The fact is on
   the answer only, not in the stored `RideRecord`, so the ride screen hands it to the summary for the window
   (`app/src/ride/forcedEnds.ts`; a reload loses it, the record does not carry it). Quitting inherits the bound. **No request waits on the
   engine under the state lock (#351):** End takes that lock, so a request holding it while a wedged engine
   does not answer would hold End. The three `Stop`s above (`end_ride`, the replacing `ride_load`, `discard`) are the only engine requests made under it, by
   design (no `ride_start` may reach the engine first), and are bounded by `STOP_TIMEOUT`. Every other
   request (`Load`, start/pause/resume/skip, and the stream requests: open, subscribe, unsubscribe, ack,
   snapshot, a window's close) is sent without the lock and waited for at most 1 s (`REQUEST_TIMEOUT`, the bounded wait in `core.rs`); the
   caller then gets the typed `engine_unresponsive` (outcome unknown, the request may still apply). The
   ride view says the engine is not answering and offers End; nothing is retried. A `Load` the new engine
   does not take releases the devices it was built with, as a forced end does. FMEA row FM-FIN-05.

### 7.10 Amendment 2026-11-11 (#585): the commanded ERG target is eased (Ruckig, rate, acceleration and jerk limits)

*Amends items 1, 2, 3, 4, 5 and 8 above and the class table of §4.4.1. Implementation: #620–#624 (§7.10.10).*

*History:*
- *Round 2 (PR #625), after a safety falsification: ramps are tracked exactly, and the rider's rates are never
  overridden.*
- *Round 3, after a second one: the rate and the ease hold on every tick of a hand-written limiter.*
- *Round 4 (2026-11-14), after a third one, on the owner's decision "spike Ruckig, then redesign": the motion is a
  tested library's, Ruckig. A third order (jerk-limited) trajectory eases every corner, ramp starts and ends included.
  The hand-written steps are deleted.*
- *Rounds 5–7: three fix rounds of that design (track 1), each after a safety falsification; the round-7 falsifier
  still found blockers, at the cap of three fix rounds.*
- *Round 8 (2026-11-15), the owner's option (b): track 2, Ruckig towards the line with a hard clamp and relaxed
  promises. It measured 180 W of excess above the plan at the defaults. Round 9 measured two remedies (§7.10.9).*
- *Round 10 (2026-11-15), owner: hybrid. Track 1's planning is kept (the lead into vertices, safe braking, the
  continuity-gated canonical line, "never rises above the plan" on planned shapes). Its X5 recovery chain is replaced
  by track 2's fallback: after 3 consecutive refusals, a ros2_control SpeedLimiter-style clamp chain that cannot fail.
  The hard clamp to `[0, M]` stays absolute. The line no longer depends on the tick that asks (the round-7 blocker 1).*
- *Round 11, fix round 1 of the hybrid, after a safety falsification at the seam between the planner and X5:*
  - *the clamp chain keeps the planner's promises: closed-form safe braking on every chain tick, aimed at the
    planner's frame;*
  - *the hand-off back to Ruckig is strictly inside the rate limits (off Ruckig's slow-answer boundary);*
  - *the planner's probes are closed form, so they cannot be refused;*
  - *X2–X4 are admitted only by unforeseeable events.*
- *Round 12, fix round 2 of the hybrid, after the falsifier at 45be306 found the chain dropping the planner's lead
  into a fall:*
  - *off the plan, the lead starts from on or below the line, so the chain and the hand-back keep it;*
  - *the extra excess a refusal window causes is bounded, `(N_ERRORS + 1)·Δt·s`, and checked against the same plan
    without refusals;*
  - *the chain's step stays inside `[0, M]` and its braking check runs on any step that rose; the model tests X2–X4's
    domain on every cut tick, and a landing within 10⁻⁹ W outside `[0, M]` is snapped as rounding, not cut.*
- *Round 13 (2026-11-16), owner: simple degraded mode. The falsifier at ec2140b passed the planner on everything; its
  three blockers were all in the fallback, which tried to reproduce the planner without Ruckig. The hybrid planner
  stays. The fallback is replaced: a refusal is retried once with every limit tightened by 2⁻²⁰ (the twin, X5a); if
  the twin is refused too, the easer is degraded (X5): the closed-form stop, then a hold, with the status
  `erg_easer_degraded`, and Ruckig again on every tick. Degraded mode makes no promise to follow the plan; it has its
  own (D1–D5). The clamp chain, the continuation, the off-plan lead, the refusal-excess bound and X5f are deleted.*
- *Round 14, after a fresh falsifier at 3ace732 (f625i) passed degraded mode and found a gap in the planner:*
  - *step 5 meets a rising line instead of waiting for it: above a rising line the command comes down at the
    descent rate and meets the line at rest, then tracks it from below (rounds 1–13 held, so a −50 % offset onto a
    0.17 W/s ramp held 151 W high for 280 s);*
  - *P7 bounds the time above the line after any downward step on any line, ramps included, and `ramp_bound` uses
    the real closing rates `r↑ − s` and `r↓ + s`, finite as `s → 0±`;*
  - *a plan or cap that is not a number is a fault (degraded, the status raised), and a cap below 0 W is 0 W.*
- *Round 15, after the falsifier at 06071c8 (f625j) confirmed round 14 and found one blocker:*
  - *a valid cap takes effect whatever the fault state (a cap drop during a NaN offset was never applied: 62.5 s
    above `M`);*
  - *a state that is not a number (origin, engagement, initial value) is a fault too, and the output is always a
    number in `[0, max(M, 0)]`;*
  - *X3 before the step keeps only the falling slope the command can still stop on the line, so it settles at `M`
    instead of falling through it (a 20 W cap under a 100 W/s fall sent 0 W, then climbed back), and X3's bound
    is `max(r↑, r↓) + a_max·Δt`.*
- *Round 16, after the falsifier at 8f8f5f4 (f625k) confirmed round 15 and found one blocker and three test gaps:*
  - *the input layer: for several events on one tick, each input keeps its last valid value and any invalid one
    raises the fault (a NaN cap after a valid one on the same tick lost the valid cap in the easer, 27.5 s above `M`);*
  - *below a falling line, safe braking meets the line at rest instead of braking to rest, so a catch-up no longer
    climbs in pulses (a D5 landing in 6.25 s against 5.29 s, present since round 14);*
  - *X3 keeps no negative curvature after reducing the slope, and a check that the command never falls below the
    line it caps after X3; the last command for a state that is not a number, and X3's bound, are pinned.*
- *Round 17, after the falsifier at 2337a68 (f625l) found no overload anywhere, one under-load D5 miss and two test
  holes:*
  - *the meet from below a falling line meets it one tick of its fall early, so safe braking accepts it on its own
    terms (7 of 400 recoveries at (50, ×1, 1) still missed D5, worst 1.31×);*
  - *X3's floor is checked over the whole window, and an invalid initial cap is a fault (pinned);*
  - *documented: in a cap or offset fault, degraded mode holds even if a valid lower offset arrives.*
- *Round 18 (2026-11-22), after the Rust port (#620, PR #693) found two design findings, both reproduced in the
  model with upstream Ruckig (the owner: fix the design first, then the port):*
  - *a stop is the closed-form stop, not a Ruckig calculation: step 6's brake and step 4's hold are the very profile
    the probes accept, under the same limits, so the twin never answers one. Finding 1: the twin's brake, under limits
    2⁻²⁰ tighter, braked longer than its probe and ended 1.6·10⁻⁶ W past 0 W, or overshot rest from the probe's
    boundary and rose; 45 of 20 000 port plans with 20 % refusals cut outside X2–X4's domain;*
  - *the slow-answer rule judges an answer onto a held line against `answer_bound`, never below the duration of a
    feasible landing, instead of `landing_bound`, which bounds a fall only to at or below the line. Finding 2: from a
    fall whose stop passes the line, the landing ends with a rise at r↑; both answers were refused, and the easer
    degraded in fault-free riding;*
  - *the same rule twice more, found by the model's 20 000-plan run of the twin answering: safe braking's tolerance
    at `M` is `ROUND_SNAP`, what step 8 snaps (a twin's landing 10⁻⁷ W above `M` was accepted, then cut by X3), and
    the twin's answer is judged under the twin's own limits (near the rate, its tighter rate was refused as slow);*
  - *a new promise, P8: a fault-free plan is never degraded, checked on every fault-free random plan;*
  - *fix round 1, after the falsifier at PR #712 confirmed both findings fixed at the root (0 domain breaks in 90 000
    twin-answered plans) and broke P8 and one P4:*
    - *`trackable` keeps two twin margins from each rate (2·2⁻²⁰·r): a slope at the rate plus floating-point noise
      (−119.9999999999988 W/s against r↓ = 120 W/s) was landed on, and both Ruckig and its twin refused the frame
      (degraded fault-free; seeds 105 and 108);*
    - *step 7's key is the frame, so the handover from a lead to the line it led into is no re-plan (it re-planned
      from a state on Ruckig's velocity boundary: a slow answer, P4 missed; seed 1001);*
    - *`answer_bound` is `feasible_landing` alone, which catches that slow answer where `landing_bound` let it pass;*
    - *the port's own finding-1 plan runs in the model (its generator ported, `port_plan`), and "the twin alone never
      degrades" is a count, not a failure (below, X5a).*
  - *fix round 2, after the falsifier at 047fe9f found the band only moved the edge (about 1 % of its band plans degraded
    fault-free; the longest episode, 54 ticks) and a pre-existing Ruckig segfault; the owner (2026-11-26): the honest
    promise; the architect: chase the near-rate case by construction:*
    - *a brief degraded episode is a numerical event, logged and counted; `erg_easer_degraded` is raised only past
      2 s, on more than 3 episodes in 60 s, or for an input that is not a number. P8 is the honest promise: every
      fault-free episode at most 2 s, the status never raised, every safety promise kept;*
    - *a piece is landed on only if its velocity budget over its duration exceeds ε/2 (`landable`); otherwise landing
      gains nothing within ε and the frame is degenerate, so it is chased. The band of two twin margins is deleted,
      and the chase is the closed-form slope change;*
    - *Ruckig is never called with the current velocity on a velocity limit: the twin alone calculates it (the
      segfault input, pinned; a 2⁻²⁰ shift of the state broke P3).*

*The design's model drives the library itself: `docs/adr/models/erg_slew.py`, with Ruckig in the loop.*

**Context.** After a real ride on 2026-11-09 (Sweet Spot 2×10, #589) the owner found the step from the end of a ramp
into the next, higher block abrupt. Item 2 left smoothing a step to the trainer, and the only ramp crank sends is
the §7.5 soft start, used only on (re-)engagement: five 1 Hz steps over 5 s, whatever the step's size. The owner's
direction (#585, 2026-11-09), binding:
- separate rising and falling rate limits as rider settings, the falling rate twice the rising by default;
- a limit on the second derivative as well: an S-curve that eases into and out of the ramp, so a step never feels
  like "falling off the stairs";
- one mechanism with the soft start, not two.

Two later owner decisions, also binding:
- 2026-11-14: spike Ruckig and redesign on it;
- the standing rule: prefer tested library primitives to hand-rolled ones.

**Terms.**

- The **plan line** `R` is item 1's controlled target before its 1 W rounding: block target × (1 + manual offset +
  coach change), clamped to `[0, M]` with `M = min(max_target_w, cap)` (the health cap when active). A `ramp` block's
  line is evaluated **on every tick** (item 3 as amended below), so it moves continuously. §7.10.2 ("The line on the
  tick grid") fixes how it is sampled and its pieces.
- A **discontinuity** is a jump of the plan line's value: a block boundary whose start differs from the previous
  block's end (§7.8 a), a skip or an edit that enters a block, a manual ± or a coach change (§7.8 b), and a raised cap
  that lets the line jump up. Neither of these is one:
  - a ramp's own motion;
  - a **vertex**, where the line's slope changes at the value the line already has: a ramp's start or end, ramp to
    ramp, or where the clamp to 0 W or `M` starts or ends.
- The **commanded target** `y` is the value sent in `Erg { target_w: round(y) }`, the position of the trajectory of
  §7.10.2. It is **on the line** on a tick when `|R − y| ≤ ε` (ε = 0.5 W, half the 1 W resolution). "Caught up" means
  on the line, nothing else.
- Item 1's rule stands for the plan line: it is never smoothed and never derived from measured power, and compliance
  compares against it (rounded, as today).

#### 7.10.1 Feed-forward on the target, never a loop on measured power

**Decision:** the easer (§7.10.2) shapes the setpoint (feed-forward). It reads only the plan line ahead and its own state,
never measured power, except for the engagement origin (§7.10.3), which is item 5's 3 s power as today.

**Why not a closed loop.** The NEO already closes the power loop in ERG: it sets brake torque τ = P/ω to hold the
page-49 target. An outer loop on measured power (a PID that moves the target until page-25 power follows a smooth
reference) would be a cascade around an inner loop whose dynamics are not yet measured (check 6's t90, #44 Part B, has
not been run), fed by a 4 Hz page-25 signal that lags by up to the 2 s of `L` (§4.4.1). Two loops on one quantity
with unknown inner bandwidth can fight and oscillate. Worse, it is unsafe in the one situation that matters: when a
rider fades, measured power falls below the target, and an outer loop would *raise* the command to catch up. That is
the §7 spiral, driven by crank. Item 1's rule exists against that; a feed-forward ramp keeps it. The one closed loop
crank has, HR steering (item 7), is slow (5 s, ±5 W) on a different quantity and stays as it is. Its output becomes a
line: each ±5 W update ramps over its 5 s interval (at most 1 W/s), so it is no discontinuity and the command stays on
it (no settle, as item 8 has it for HR-steered steps; not yet implemented, so this binds its implementation).

**Write rate (an assumption, checked in #624).** The easer runs on every engine tick (4 Hz) and the engine sends
`Erg { round(y) }` whenever the rounded value differs from the last one sent, as today. The writer (§4.4) bounds what
reaches the NEO: at most one message per tick, the newest value replacing an unsent one in the `control` slot, and
the reserved page-71 poll taking its tick each second. During an ease, and on a ramp steeper than 1 W per tick
(4 W/s), page 49 is therefore written on about three ticks in four, for as long as the ease or the ramp lasts (a ramp
for minutes). **That the NEO takes page 49 at that rate rests on the Tacx document's 4 Hz, the premise of §4.4, not on
a capture:** Part A's driver run made 60 ERG changes in about 6 minutes, never a sustained per-tick sequence. #624
measures it: a `hil_fec` observation of page-71 echo latency and agreement under per-tick page-49 writes (an ease and a
2-minute ramp), and the same figures from a `.fecap` of the owner's ride.
*If echoes lag past `L`.* Nothing in the control path changes: the following machine (§4.4.1) does not alter commands.
An ERG component whose echoes stop agreeing goes `not_following` within its documented bound (`L + 2·P_c + T_mismatch
+ r`, 6 s + r for ERG), the ride status says the trainer is not following, and those seconds are excluded from
compliance (item 8). That is the honest reading of a trainer that is not taking the writes. A measured lag past `L`
amends this section (for example a lower write cadence for eased values); there is no fallback in code.
1 Hz updates (item 3 as it was) were rejected: at the default rates (§7.10.4) they are 20–40 W steps every second
during an ease, and on a ramp they make the easer's input a staircase it would ease every second (the round-1
defect: 59 of 60 s of a ramp excluded from compliance).

**Following (§4.4.1).** The desired mode the following machine sees is the commanded one. Desired changes are not
inputs to it (guarantee 3: "desired changes in between, at any rate, change nothing"), and an echo agrees with any
value desired within `L` = 2 s, so an echo of a value written up to two ticks earlier agrees. The desired history
gains at most one value per tick. The class table is amended: every eased update and every per-tick ramp update is
`Continuous`; only the discontinuities and the engagement are `Transition` (unchanged rows).

#### 7.10.2 The easer: Ruckig, configured, and crank's rules around it

**Decision: the motion is Ruckig's.**
- Ruckig is a jerk-limited online trajectory generator, Community edition, MIT (pantor/ruckig).
- The engine uses its pure-Rust port `rsruckig` (#620). The design model uses the upstream C++ library through its
  Python bindings.
- Every tick, the engine hands Ruckig three things: the commanded target's state, a target state on the plan line,
  and the rider's limits. It sends the position Ruckig's trajectory reaches one tick later.
- crank's own part, all of it below, is this:
  - which target state, and in which frame;
  - when to re-plan;
  - three cuts that only lower or stop the load.

*The spike (2026-11-14).* Candidates, checked that day (crates.io, PyPI, GitHub; downloads are all-time):

| Candidate | What it is | Licence | Maturity | no_std / wasm | Fit |
|---|---|---|---|---|---|
| **Ruckig** (pantor/ruckig, C++17) | Time-optimal, jerk-limited trajectory from any state (position, velocity, acceleration) to any target state; position and velocity interfaces; asymmetric velocity and acceleration limits | MIT (Community); position limits, intermediate waypoints and tracking are Pro (closed) | 1 450 stars, v0.19.4 (2026-07-15), 445 commits by its author, used in MoveIt 2 and Franka; 27 open issues, several on numerics in step 1 (#269, #240, #160, #123) | C++, no wasm build; Python wheels for macOS arm64, Linux, Windows | **The algorithm.** Used by the model |
| **rsruckig** (petrikosk/rsruckig, Rust) | A port of Ruckig, plus its own position limits, a tracking interface (`Trackig`) and waypoints | MIT | 23 releases since 2023-12, v3.0.1 (2026-08-29), 107 594 downloads, 31 stars, 0 open issues; 47 tests, none randomized; no MSRV declared; 2 main maintainers (details below) | `no_std` + `alloc` (features `libm`, `alloc`); pure Rust, so it builds for `wasm32` | **Chosen for the engine (#620).** Its extra features are not upstream's and are not used (position limits only clamp a constant; the plan line moves) |
| `ruckig` crate | Rust bindings to the C++ library | MIT | 3 versions, 1 794 downloads | C++ build, no wasm | Rejected: a C++ toolchain in the core's build for no gain over the port |
| `ferromotion-ruckig` | Another Ruckig port | MIT/Apache-2.0 | 65 versions since 2026-07, 1 702 downloads | Rust | Rejected: two months old, no track record |
| `s_curve` | Rest-to-rest S-curve profiles | MIT/Apache-2.0 | v0.1.7 (2023), 13 545 downloads | Rust | Rejected: cannot start from a moving state (a mid-ease change, a ramp) |
| `scurve_motion`, `caliper-motion`, `taktora-motion-core` | S-curve and motion-profile crates | Apache-2.0 / MIT | single maintainers, under 1 000 downloads each | Rust | Rejected: no state-to-state online generation, too young |

**`rsruckig` in detail** (checked 2026-11-14 from crates.io, its repository and its CI file; not built, since cargo
builds were barred this round while the build disk was below its floor):

- **MSRV.** None declared: crates.io's `rust_version` is empty for 3.0.1, which is edition 2021. Its dependencies
  declare `arrayvec` 0.7.6 → 1.51, `num-traits` 0.2.19 → 1.60 and `thiserror` 2.0.12 → 1.61. crank's toolchain is
  1.96.0 (`rust-toolchain.toml`, workspace `rust-version = "1.96"`), well above every declared floor. #620 confirms it
  by building on 1.96 in CI (`cargo build`/`test`, `-p crank-engine`).
- **Test coverage.** No coverage figure is published. Its `test_suite` has 47 `#[test]` functions:
  - 13 unit, plus 1 over a file of known inputs;
  - 12 for position limits, 6 + 2 for tracking, and 13 for waypoints.

  Its CI runs `cargo build` and `cargo test` on `ubuntu-latest`. It has **no randomized test**, whereas upstream's
  `test_target.cpp` runs 256 × 1 024 random trajectories per suite. #620 closes that gap for our use: its property
  tests and golden vectors cross-check `rsruckig` against upstream through this model, within 1e-6, over the same
  random plans.
- **Fallback, if `rsruckig` proves inadequate** (disagrees with upstream beyond 1e-6, refuses the bare #269-class input of §7.10.2's X5, or
  is abandoned):
  1. fix it upstream in `rsruckig`, porting pantor/ruckig#270 and any other upstream fix (MIT, 2 maintainers), and pin
     the fixed release;
  2. if a fix cannot land, vendor `rsruckig` into the workspace as a pinned fork with the fix and its tests;
  3. as the last resort, the `ruckig` crate: bindings to the upstream C++ library, MIT. It brings a C++ toolchain into
     the core's build, and its own wasm build is not needed, since the app does not run the easer (§7.10.5).

  None of these changes the design: the engine's contract is the mapping and the rules of this section, and the
  model checks whichever implementation is used.

Python bindings for Ruckig are not in nixpkgs (checked 2026-11-14), so the model is not a flake check yet. #634
tracks that; until then #620's Rust property tests on `rsruckig` are the CI gate.

**Determinism.**
- Ruckig is closed-form: polynomial roots, no iteration seeded by time or randomness. The same input on the same
  build gives the same trajectory.
- Across platforms and between the C++ library and the Rust port, results agree to floating point, not bit for bit.
  The port uses `libm`/`std` functions such as `cbrt` and `acos`, whose last bits differ between platforms.
- So #620's golden vectors compare with a tolerance of 1e-6 W, W/s and W/s². The model and the port must agree on
  every vector within it.

**The mapping.**

| Our quantity | Ruckig | Limit |
|---|---|---|
| commanded target `y` (W) | position (1 DoF) | none in Ruckig (Community has no position limits); 0 W and `M` are crank's (X3, X4) |
| its slope `v` (W/s) | velocity | `max_velocity = r↑ = rise`, `min_velocity = −r↓ = −rise·factor` |
| its curvature `a` (W/s²) | acceleration | `±a_max`, `a_max = 2·rise/τ` |
| the ease | jerk (W/s³) | `j_max = 4·rise/τ²` |

`τ = ease` is the **ease time**: from rest to the full rising rate in exactly τ, as one S-curve. The acceleration is a
triangle rising to `a_max` in τ/2 and back to 0. A fall uses the same acceleration and jerk limits, so it reaches the
falling rate `r↓ = f·r↑` in `τ·(1 + f)/2`.
- One pair of limits for every move: a change of direction never changes the limits under a moving state. The model
  found that per-direction limits make Ruckig fail on a state a previous trajectory produced (a velocity overshoot of
  the new, smaller limits).
- Velocity, acceleration and jerk all hold inside a Ruckig trajectory by construction. The properties below check
  them on every tick anyway, with the library in the loop.

**The line on the tick grid** (round 3's sampling, kept):
- Tick `k` starts at `t_k = k·Δt`, with Δt = 0.25 s. The plan as a function of time, `P(t)`, is each block's value on
  `[start, start + dur)`: a steady block's target, or a ramp's `from + (to − from)·(t − start)/dur`.
- Block durations are on the 0.25 s grid, so every boundary is a tick.
- `R_k = clamp(P(t_k)·(1 + offset + coach), 0, M)`, sampled at the tick's start. This is dev's
  `frac = elapsed/dur` (`crates/crank-engine/src/erg/policy.rs:219`): a ramp's first tick carries its `from`, and
  the next block's first tick carries its `to`.
- The line is a list of **pieces**, built in canonical form from tick 0 every time, so it never depends on the tick
  that asks:
  1. each block's line (multiplier applied), joined if it starts where the previous block ended;
  2. joined lines whose slopes agree within `SLOPE_TOL` = 10⁻⁹ relative (max(1, |slope|)) are **merged into one
     line**, its slope recomputed from the merged endpoints;
  3. a merged slope within `SLOPE_TOL` of 0 is exactly 0. Float noise in a flat block's endpoints must not read as
     a rising or falling line: in round 7, a slope of 7.7·10⁻¹⁴ W/s read as rising held the command 0.75 W above a
     0 W line;
  4. each line is split where the clamp to `[0, M]` starts or ends, and a clamped piece is flat at 0 W or `M`;
  5. **after the clamp, a piece is joined to the previous one only if the clamped line continues there**:
     - its first tick's value must equal the previous piece's value at that tick within `VALUE_TOL` = 10⁻⁶ W;
     - inside one line, where the clamp starts or ends, a piece is joined (a vertex);
     - a block that started where the unclamped line ended can still jump after the clamp, for example a ramp that
       falls from above `M` within one tick. That is a discontinuity, not a vertex.
  6. adjacent pieces are **merged after the clamp** only if they are joined in this sense, start where the previous
     one ends, and have the same slope within `SLOPE_TOL`. In practice these are two blocks both held at `M`, or both
     at 0 W.
     - Round 6 merged on slope alone, so a flat piece at `M` swallowed the next, lower flat block. With a cap of 250
       and the plan 100 W 10 s, 300 W 4 s, a ramp 300 → 150 W over 0.25 s, then 150 W 30 s, the line stayed at
       250 W; at (50, ×1, 4) the load went 232.9 W above the plan.
     - The 0 W mirror (a ramp from exactly 0) had the same fault.
     - The spec now says what the model does, and round 7's generator draws both shapes.
  7. **only then** are the pieces that end at or before tick `k` dropped (round 10). Round 7 dropped them before the
     merge after the clamp, so a merged piece's start depended on the tick that asked: the round-7 falsifier's
     blocker 1. The model checks it as a property: for 2 000 random plans, every multiplier and cap, and ticks across
     each plan, the line returned at tick `k` is exactly the tail of the line at tick 0. The line is also canonical:
     no two adjacent pieces are joined, contiguous and collinear.

  So a ramp split into blocks of one slope (an editor's split, a file format's, endpoints with float noise) gives the
  same pieces as the single block: **exactly at multiplier 1** (the merged slope is recomputed from the merged
  endpoints), and **within 5·10⁻¹³ W otherwise** (the multiplier's rounding). Hence it gives the same Ruckig inputs and
  the same commands; Ruckig is deterministic. The model checks it at multiplier 1 on 300 random splits with noisy
  endpoints: difference 0 W. In round 5, a split
  at slopes 10⁻¹³ apart was a lead vertex with a velocity cap the state was outside, which gave Ruckig refusals and a
  47 W undershoot.
- A piece's start is a **vertex** when the line is continuous there and the slope changes (not collinear), and a
  **discontinuity** when it jumps.
- The easer's frame and lead keys are compared within floating point (10⁻⁹ relative), so two representations of one
  line never count as a new input. A lead is identified by the vertex it leads into, and its timing test admits ties
  (+10⁻⁹ s).
- The line ahead is known up to the plan's end or the next event (skip, ±, coach, cap, engagement, edit). Each event
  re-plans.

**Per tick.** The engine computes tick `k`'s command from the state `(y, v, a)` at tick `k − 1`, in this order:

1. **Cap (X3).** If `y > M`: `y ← M`. The slope and curvature are kept if they fall and set to 0 if they rise, so a
   cap that drops below a falling command never stops the fall. The cap is never eased.
2. **The frame is the piece in force over the step.** The step from `t_{k−1}` to `t_k` belongs to the piece in force
   on tick `k − 1`: the backward-slope convention of the line on the tick grid.
   - At a vertex on tick `k` (a kink, the line continuous there), the step still uses the previous piece, and the new
     piece takes over from the next step.
   - Where the clamp starts or ends, and at a discontinuity, the new piece is used at once.
   - Ruckig works in the frame of that piece, a line `c + ŝ·t` moving at its slope `ŝ`:
     current = `(y − line, v − ŝ, a)`, target = `(0, 0, 0)`. That means "on the line, moving with it", so a ramp is a
     constant-slope target, not a moving one.
   - *Round-4 fix:* round 4 used the new piece extended back one tick. At a ramp-to-ramp vertex that put the command
     "ahead" of a steeper line, so Ruckig landed on it from above while rising, and the rise was cut. For example, a
     37 → 49.5 W/s vertex at (50, ×2, 1) was cut from 37 W/s to 0 in one tick. The round-4 falsifier found 2 701 such
     slope pairs.
3. **Lead into a vertex (when the plan says so).** At the next vertex:
   - **Where:** where the slope falls (a rising ramp's end, a falling ramp's start, ramp to falling ramp), or where a
     fall ends without a rise starting (a falling ramp's end into a flat or gentler fall).
   - **When:** from the tick where the time to the vertex is at most half the S-curve between the two slopes (Ruckig's
     velocity-interface duration from the current state) plus one tick.
   - **How:** the frame becomes the next piece's line, extended back. The velocity is capped at the current piece's
     slope: at most `ŝ` before a slope fall, at least `ŝ` before a fall's end.
   - **Effect:** the command eases into the vertex on the side that lowers the load. It is below the line before a rise
     ends; it brakes the fall early, above a falling line, before a fall ends.
   - **Where the slope falls, only from on the current line** (within ε at tick `k − 1`). The next line extended back
     lies above the current one, and the velocity is capped at the current slope. From above, aiming at it would raise
     the command above the plan (seed 3, plan 15889: a steep ramp running into the cap, pinned). From below, the cap
     would hold the command back from the line (round 6: a flat clamp at the cap followed by a fall). A fall's end
     aims below the current line, so it has no such condition.
   - **Never at a vertex that starts or steepens a rise:** leading there would raise the load before the plan does.
     There the command starts the S-curve on the vertex's tick and lags below the line.
4. **A line Ruckig cannot follow.** Where `|ŝ| ≥ r` in its direction (a ramp at or above the rider's rate), the target
   state "on the line" is infeasible.
   - **Near the rate means landing gains nothing within ε** (round 18, fix round 2; it replaces fix round 1's band of
     two twin margins). A piece of the line with slope `ŝ` and duration `T` (its ticks × Δt) is **landable**, landed on
     in its frame, only if its velocity budget `b` (`r↑ − ŝ` for `ŝ ≥ 0`, `r↓ + ŝ` for `ŝ < 0`: the speed at which
     the command can close a gap from behind) satisfies `b·T > ε/2`. Any other piece is chased here. The derivation:
     - *Landing gains nothing on such a piece from behind it.* A gap of more than ε, the only gap P7 and D5 bound,
       closes at most at `b`, so it takes more than `ε/b ≥ 2T`, longer than the piece; `ramp_bound` is longer still.
       That is the gap below a rising piece and above a falling one (P7 on a falling piece closes at `r↓ + ŝ = b`).
     - *What is given up: above a rising piece near r↑.* There the meet (step 5) would close at `r↓ + ŝ`. A piece that
       is not landable is chased like a line at the rate instead: the command stops and the line comes up to it at
       `ŝ ≈ r↑`, so the time above it is `Δ/ŝ` plus the stop, not `ramp_bound`. That meet is exactly the frame Ruckig
       refused (band.py 504 plan 1412 was a meet). P7 is promised on landable pieces only, as it was on lines strictly
       within the rates; the hold is bounded, and the line rises at the rider's own full rate.
     - *The chase stays on the line.* Chasing at the rate is the time-optimal catch-up, and it drifts from the line
       by at most `b·T ≤ ε/2` over the whole piece. That is inside "on the line" (ε) and inside the ε/2 that safe
       braking already allows above the line. This is the worst-case tracking error the chase adds; the lag behind an
       eased start is the same as on a line at the rate.
     - *The frame is well-conditioned wherever the easer lands.* A piece lies inside `[0, M]`, so `|ŝ|·T ≤ M`, and a
       landable piece has `b/r ≥ ε/(2M)` to first order: 1.25·10⁻⁴ at M = 2 000 W. Every refused frame the falsifiers
       found was at `b/r ≤ 1.5·10⁻⁵`: fix round 1's band edge (min2, dn) and band.py seed 504 plan 1412 (`ŝ` =
       49.99974 W/s against r↑ = 50, frame limit 2.6·10⁻⁴ W/s, Ruckig and its twin refusing 54 ticks in a row, fault
       free). Fix round 1's band only moved that edge.
     - *It covers the band.* For `b ≤ 2·2⁻²⁰·r`, `b·T ≤ 2·2⁻²⁰·M < ε/2` for every `M` up to 65 535 W (`max_target_w`
       is a u16). A ramp at the rate plus floating-point noise (−119.9999999999988 W/s against r↓ = 120 W/s, seeds 105
       and 108, pinned) is chased. The band is deleted.
     - The model checks the edge: pieces of 4 to 4 000 ticks at `b·T` = 1.01·ε/2 and 2·ε/2, from moving states, are
       landed on by Ruckig and by the twin without a refusal, and 0.99·ε/2 is not landable.
     - P7's and D5's checks use the same predicate, with the piece the line is on.
   - The command **chases it at the full rate**, towards where the line is on tick `k`: `+r↑` at or
     below a rising line, `−r↓` at or above a falling one. "At" means within ε: on the line counts as behind it, so a
     command engaged a fraction of a watt above a steep rise chases it rather than holding (round 6; a golden plan
     pins it).
   - If the line is moving towards the command, the target velocity is 0: the command holds, and the line comes to it.
     Since round 18 the hold, a stop like step 6's brake, is the closed-form stop, not a Ruckig calculation.
   - Since fix round 2 the chase is the closed-form slope change too (the probes' `slope_change` to the target slope,
     the velocity interface's own time-optimal profile), so no velocity target is ever a Ruckig calculation. Rounds
     4–18 used Ruckig's velocity interface, with the target 2⁻²⁰ inside the rate.
   - A line at *exactly* the rate counts here too. After an eased start, the command can only lag it.
5. **Above a rising line, come down and meet it (round 14).** If the command is above a rising line by more than ε on
   tick `k`, Ruckig plans in the line's frame onto the line with the command **at rest** there (target velocity `−s`
   in the frame), within the rates. The command comes down at the descent rate, never rises while above the line, and
   meets it at rest; from on the line, the next tick tracks it from below (step 4). This covers a downward step onto a
   rising ramp (skip, ±/coach, cap), a fall that meets a rising ramp, and an engagement above one.
   - Without the rest target, Ruckig's time-optimal landing from above a fast-rising line rises while still above it;
     for example, an engagement at 61.5 W on a 34.7 W/s ramp at (50, ×1.5, 1), found in seed 585's plan 442 and pinned.
   - Rounds 1–13 held at rest instead and let the line come up, so the time above the line was `Δ/s`. The round-14
     falsifier (f625i) set a −50 % offset 25 s into a 300 → 350 W ramp over 300 s at the defaults: the line dropped to
     152 W and the command held 303 W for the remaining 280 s. With the meet it is at the line within 6.25 s. The
     repro is pinned, and failed P7's ramp check before the fix.
6. **Safe braking.** A step after which the command **rises or will rise** is taken only if the new state itself, on
   its own tick, and then the braking trajectory from it stay at or below the plan line known ahead, tick by
   tick, until the command is at rest. The candidate's own tick was added in round 6: a line that dips 0.5 W for one
   tick and then climbs steeply let a chase step overshoot the dip (seed 1, plan 10743 of round 6's generator).
   - "Will rise" means `v > 0`, or a braking fall whose curvature will carry it past rest: `a > 0` and
     `v + a²/(2·j_max) > 0`.
   - The braking trajectory is the time-optimal stop to `v = 0` under the same limits, in closed form (round 11 for the
     probe, round 18 for the brake that runs; below). It may pass the line by at
     most ε/2, strictly inside X2's ε, so a braking path that is accepted is never cut (seed 2, plan 19521, pinned).
     It may not pass the cap `M` beyond floating point, `ROUND_SNAP` = 10⁻⁹ W, so a ramp that runs into the cap is
     braked to rest exactly at `M` (seed 585, plan 7929, pinned). With no tolerance, a time-optimal landing on a cap
     line was refused by float noise and re-approached in cycles (round 6).
     - Round 18: the tolerance is `ROUND_SNAP`, what step 8 snaps, instead of 10⁻⁶ W, so the probe accepts nothing that
       step 8 then cuts. The 0 W probe already had it. At 10⁻⁶ W a landing onto `M` answered by the twin (its tighter
       limits overshoot `M` by about 10⁻⁷ W from a state the rider's limits stop exactly at `M`) passed the probe, and
       X3 cut it with no event pending (the model's plan 18585 + 12602, pinned; likely the class of the port's one X3 in
       finding 1, which the port re-runs). Ruckig's
       own landings stay within 10⁻⁹ W (round 12), and seed 585's plan 7929 still passes.
   - A step that leaves the command falling is taken only if its braking trajectory stays at or above 0 W.
   - **Below a falling line, it meets the line at rest (round 16, f625k).** Where a rising step is rejected below a
     line falling on a landable piece (not leading into a vertex; fix round 2: `landable`, step 4), Ruckig plans in the line's frame onto the line
     with the command at rest there, as step 5 does from above. The meet's step is checked by safe braking like any
     other. Each tick tries the ordinary plan first and meets again where safe braking rejects it; a re-plan from a
     state on the meet is the same meet, so nothing is kept.
     - The time-optimal plan onto a falling line passes slope 0 still decelerating, so its peak is below the line.
       The probe, a stop to rest, peaks higher from the same state, so the step was rejected. The command braked to
       rest, re-planned and climbed in pulses: at (50, ×4, 1), about 6 W/s against `r↑` = 50 W/s, and stalled at rest
       while the line came down to it.
     - In the falsifier's case A353 (a recovery at rest 50 W below a line falling at 4.1 W/s), the landing took
       6.25 s against D5's `ramp_bound` of 5.29 s. With the meet it lands in 2.5 s. D5's bound is right; the planner
       missed it, and the case is pinned.
     - **One tick early (round 17, f625l).** The meet aims at rest `|s|·Δt` below the line, one tick of the line's
       fall early, not on the line.
       - Meeting the line itself, the command comes to rest between ticks. By the next tick boundary the line has
         fallen up to `|s|·Δt` below that rest point, so the probe, sampled on ticks, rejected the meet unless that
         was at most ε/2. A353 passed by luck: at (50, ×1, 1), 7 of 400 recoveries still missed D5, the worst by
         1.31× (a −5 W/s ramp, landing in 4.5 s against 3.79 s, in 6.25 W/s pulses).
       - Comparing the probe with the line at its real end time instead would be unsound. The meet's last step
         rises to its peak and could end that tick up to `|s|·Δt` above the line, against P5, and X2 would cut it.
       - One tick early, the rest point is at or below the line at every tick boundary. The probe from the
         candidate, the meet's own tail or a lower stop, passes on its own terms, and the line comes down to the
         command within one tick.
       - Pinned: the falsifier's repro, its second case (−3.75 W/s, 52 W below) and 360 recoveries at (50, ×1, 1),
         with 0 misses. No rising tick ends more than 0.25 W above the line.
     - The probe stays the stop to rest, so degraded mode is still the very stop safe braking accepts.
   - Otherwise the command eases out from the current state until it is at rest.
   - **The brake is the probe's own stop (round 18, finding 1 of PR #693).** The brake is the closed-form
     time-optimal stop from the current state, the profile the probe accepted that state on, under the same limits.
     It is not a Ruckig calculation, and neither is step 4's hold, which is a stop as well.
     - Rounds 4–17 calculated the brake with Ruckig's velocity interface. Where Ruckig refused it, the twin answered,
       with every limit 2⁻²⁰ tighter than the probe's, and that is a different profile:
       - It brakes slightly longer. A landing the probe accepted exactly on 0 W ended 1.6·10⁻⁶ W below it, past
         `ROUND_SNAP`, and X4 cut it with no event pending.
       - From a state exactly on the probe's will-rise boundary (`v + a²/(2j) = 0`, a chase's brake at (30, ×3, 1.5)),
         its smaller jerk carried the stop past rest, so the command rose while 8.8 W above a line at 0 W, and X2 cut it.
       - The port measured 45 such cuts in 20 000 plans with 20 % of first calculations refused and the twin
         answering (29 X4, 15 X2, 1 X3). The model's own generator finds the same (2 of the first 300 plans with
         seed 1), and both of its plans are pinned with a single refused tick.
     - Why not a margin: a margin for the twin's slack (10⁻⁶ W here, growing with the stop) would be a tolerance with
       no derivation. Probing under both limit sets would still leave a mixed path unchecked: a twin brake continued
       by a Ruckig re-plan from its state, which is how the X4 plan ended. With the brake being the probe's own
       profile, what the probe accepts is exactly what runs.
     - The stop is the closed form that degraded mode already runs (round 13) and the probes already use (round 11),
       covered by property tests against dense sampling. Ruckig's own answer to it is the same profile, so it added
       only the refusal path.
     - Consequences:
       - A brake cannot be refused, so round 13's "a refused braking trajectory degrades" is gone.
       - The twin now answers only landings, meets and chases, and safe braking probes every one of their steps
         again.
       - Degraded mode is still this stop. It differs from the brake only in being entered on a refusal and in
         raising its status.
   - This is what eases, without a cut:
     - a short block followed by a lower one: the command reaches rest by the boundary, below the plan;
     - a fall that meets a drop;
     - a falling ramp that ends at 0 W.
   - *Round-5 fix:* round 4 checked only `v > 0`. One tick later, a braking fall's own curvature made a rise above the
     line inevitable, and it was cut.
7. **Re-plan only on a change.** A trajectory is calculated when its input changes and otherwise sampled tick by tick:
   - a new frame or piece;
   - a lead, chase or brake starting;
   - a cut;
   - an event, or an engagement.

   The model counts calculations on an unchanged input, and they must be 0. This is how an online generator is meant
   to be used, and it keeps Ruckig's step-1 failures rare (below).
   - **The input is the frame** (round 18, fix round 1): the line `c + ŝ·k·Δt`, the limits, the target kind and the
     cap. A lead's frame is the next line's, so when that line takes over with the same limits nothing is calculated.
     The lead's vertex is kept apart, so a lead continues only into its own vertex.
     - Rounds 4–18 keyed the lead and the line apart and re-planned at the handover, from a state sampled off the
       trajectory in force. At (8, ×3, 3) that state sat on Ruckig's velocity boundary (`v + a²/(2j) = r↑`), Ruckig
       answered its slow profile (26.40 s), the slow-answer rule let it pass (below), and the landing missed P4
       (seed 1001, plan 4468; pinned).
8. **After the step.** A cut is named (an exception) only if it changes the state by more than floating point:
   1e-6 W, 1e-5 W/s, 1e-4 W/s². A landing that ends 1e-9 W past the line is clamped, not cut.
   - **X2:** a step that would end above the line and higher than it started stops instead (`y` kept, `v = a = 0`).
   - **X4:** `y < 0` gives `(0, 0, 0)`.
   - **X3:** `y > M` gives `(M, 0, 0)`.
   - Every named cut forces a re-plan.
   - Round 4 also had an "X2 before the step", which cut a rising state above the line before planning. It is
     removed as redundant: deleting it changed no property in any check (the mutation of §7.10.7), because the X2
     after the step covers it.
9. **Command:** `Erg { target_w: round(y) }`.

**If Ruckig refuses an input: the twin (X5a), then degraded mode (X5) (round 13).**

*The cause.*
- Ruckig 0.19.4 refuses some valid inputs with "error in step 1". This is upstream pantor/ruckig#269: in
  `PositionThirdOrderStep1::time_all_none_acc0_acc1`, a root that rounds a few ulps past its admissible time interval
  is discarded. It happens at the distance where the acceleration plateau vanishes, `2·a_max³/j_max²`. The open
  upstream pull request #270 admits such roots within 16 ε.
- With our mapping (`a_max = 2·rise/τ`, `j_max = 4·rise/τ²`), that distance is exactly **Δ = rise·ease**, and the
  peak slope `a_max²/j_max` is exactly the rate. So a rest-to-rest step of Δ = rise·ease lands on a double boundary.
- Over every valid tuning (6 955) × every Δ on the 0.25 W grid up to 600 W, both directions (33 384 000 inputs),
  Ruckig refuses **516, every one at |Δ| = rise·ease**. Some are whole watts (33 W at (11, ×2, 3); 75 W). The
  defaults are not affected.
- 300 000 random moving-frame states, with slopes, curvatures and gaps drawn over the tuning grid, gave 0 refusals.
- Round 5's X5 continued the trajectory in force, but a refused rest-to-rest step re-plans from the identical state
  every tick. So it held forever: 233 W for 600 s at (11, ×2, 3), against P7's 6.75 s.
- **The bare input**, pinned in the model as the #269-class regression and as #620's first `rsruckig` test:
  position 41.25, velocity 0, acceleration 0, target (0, 0, 0), `max_velocity` 15, `min_velocity` −22.5,
  `max_acceleration` 10.909…, `max_jerk` 7.934… (rise 15, ×1.5, ease 2.75).

- **A second symptom of the same boundary class** (found by round 6's generator): a state whose slope will reach
  the velocity limit exactly is *accepted*, but answered with a valid, slower profile. That is `v − a²/(2j)` equal
  to `min_velocity` (here −24 W/s) on a fall with `a < 0`, or `v + a²/(2j)` equal to `max_velocity` on a rise with
  `a > 0`; such a state is left by a chase at exactly the rate.
  - Over 100 000 such boundary states drawn over every valid tuning, 13 200 answers are slower, by 0.02 % to 99 %
    (521 by less than 10 %).
  - Falling 631.5 W from (−23.47 W/s, −2.12 W/s²) at (8, ×3, 2.75), Ruckig returned 52.14 s against a time-optimal
    29.07 s, and P7 caught it. That is seed 585, plan 4670 of round 6's generator, pinned. Since round 10 such an
    answer is not accepted ("What counts as a refusal", below).

*What happens on a refusal* (round 13, the owner's ruling, 2026-11-16). Rounds 10–12 answered a refusal with a
fallback that tried to reproduce the planner without Ruckig: the continuation of the trajectory in force, then a
SpeedLimiter-style clamp chain aimed at the planner's frame, with its own lead, braking check and hand-off. Each fix
round closed the last finding and opened a new one. At ec2140b the falsifier passed the planner on everything, and
its three blockers were all in the fallback: the chain's `[0, M]` clamp at a cap event broke P3 (41× `j_max`), the
refusal-excess bound was exceeded (79 W against 46 W), and the off-plan lead fired from any distance below the line
(125–193 W below the plan). **The fallback is deleted.** A refusal is answered in two steps, neither of which tries to
follow the plan:

- **X5a, the twin.** A refused calculation is retried once, on the same tick, with every limit tightened by
  `TWIN·max(1, |limit|)`, `TWIN` = 2⁻²⁰: `max_velocity` and `min_velocity` towards 0, `max_acceleration` and
  `max_jerk` down. This is round 6's twin. Over the 33 384 000 rest-to-rest inputs of the sweep above it recovered
  every one of the 516 refusals, with no double refusal. In the model, every refusal of the suites without fault
  injection is recovered by the twin (all 19 of the Δ = rise·ease steps over every 35th tuning, and every refusal in
  the random plans).
  - **What counts as a refusal.** Ruckig's errors, and an answer the engine does not accept: a trajectory onto a held
    line (a flat frame, the rider's limits) slower than `answer_bound` for that move (round 18, below; the second
    symptom above). Without it the persistent-suite plan 128 was answered with 61.3 s where 31.4 s is time-optimal. **The rule
    applies to the twin's answer too: a slow twin answer is a refusal.** The twin is not always fast: its tightened
    limits carry the same boundary, shifted. From a state whose slope will reach the twin's own `min_velocity` exactly
    (`v − a²/(2j)` on it), at (20, ×1.25, 1), (845.72 W, −23.94 W/s, −13.05 W/s²) onto a held line 491.1 W below,
    Ruckig answers the first calculation in 20.2 s and the twin in 39.1 s, past `landing_bound` (24.1 s), which is
    `answer_bound` there. The model pins that input.
  - **`answer_bound` (round 18, finding 2 of PR #693).** An answer's duration is the time to be on the line at rest.
    `landing_bound` bounds that only where the command does not pass the line on its way: for a fall it is P7's bound,
    at or below the line. From a state whose stop passes the line (a fall that overshoots below it), the landing ends
    with a rise at r↑, and even the time-optimal answer can take longer than `landing_bound`.
    - The finding: at (10, ×4, 1.5), the line jumps 7.5 W up while the command falls at −31.3 W/s, 0.47 W above the new
      line. Ruckig and its twin both land in 12.38 s, against `landing_bound`'s 11.83 s. Both answers were refused,
      and the easer degraded in fault-free riding (2 of 20 000 port plans). The plan is pinned in the model.
    - `answer_bound = feasible_landing` (fix round 1; round 18 first took the larger of it and `landing_bound`).
      `feasible_landing` is the duration of one landing crank
      computes in closed form: the time-optimal stop from the state (`T_s`, ending `x_s` away), then a rest-to-rest
      move over the gap left, `g = Δ − x_s`, in its own direction, `|g|/r + T_e` (r↑ and τ for `g > 0`, r↓ and
      τ(1 + f)/2 for `g < 0`), plus P4's 0.75 s. For the finding that is 13.13 s.
    - The derivation:
      - The stop ends at rest where the move starts, so the two form one feasible trajectory under the rider's
        limits that lands at rest on the line.
      - A rest-to-rest move of `D` takes at most `D/r + T_e`. It takes exactly that where it reaches the rate, and
        less where it does not: its time is concave in `D`, with slope `1/r` where the rate is first reached.
      - So the time-optimal landing never takes longer than `feasible_landing`, and a time-optimal answer is never
        refused.
      - The 0.75 s covers floating point and the twin's tightening (about 2⁻¹⁹ of the duration).
    - Where the stop does not pass the line, `feasible_landing ≤ landing_bound`. Its stop is the exact one, within
      `landing_bound`'s bounds on the stop's time (`|a|/j + v_eff/a_max + a_max/j_max`) and distance (`v_eff·T`), and
      the move is in the same direction as `landing_bound`'s. So an accepted answer keeps P4/P7 from the state it is
      planned from, and the rule is stricter than round 13's there. The bound exceeds `landing_bound` only where the
      stop passes the line, and only to the duration of a landing crank can name.
    - Why not the larger of the two (round 18 before fix round 1): `landing_bound`'s generous stop terms let a slow
      answer through. From the velocity-boundary state of seed 1001, plan 4468 (step 7), Ruckig's 26.40 s was below
      `landing_bound`'s 26.45 s; `feasible_landing` is 19.20 s, so it is refused and the twin answers in 15.45 s. The
      input is pinned.
    - It is not a widened tolerance: every answer slower than a named feasible landing is refused. The pinned slow
      answers (61.3 s against 31.4 s; the twin's 39.1 s against 24.1 s) are refused as before.
    - The model checks the two inequalities on 20 000 random states. No Ruckig answer away from the velocity boundary
      is slower than `feasible_landing`, and wherever the stop does not pass the line, `feasible_landing ≤
      landing_bound` holds.
    - Ramp frames keep `ramp_bound`, which already takes the gap after the stop in either direction (round 13b) and
      the slower rate where the direction is not known.
  - **Each answer is judged under its own limits (round 18).** The twin's answer is judged against `answer_bound` or
    `ramp_bound` with the twin's limits, the ones it ran with: the rates, `a_max` and `j_max` each times 1 − 2⁻²⁰
    (each is at least 1), the ease times unchanged.
    - Rounds 13–17 judged it under the rider's limits. On a ramp near the rate, the closing rate `r↑ − s` (or
      `r↓ + s`) is small, and the twin's 2⁻²⁰ tighter rate makes its time-optimal answer slower than the rider's
      `ramp_bound` by far more than the 0.75 s margin. With the first calculation refused, the easer degraded on a
      valid twin answer (the model's plans 18585 + 16175 and + 1882, ramps at 39.98 W/s against r↑ = 40 W/s and
      at −49.99 W/s against r↓ = 50 W/s).
  - **Ramp frames too (round 14).** On a line of slope `s` strictly within the rates, with the rider's limits, an
    answer slower than `ramp_bound` is a refusal as well. Round 10 had tried a bound on ramp frames and rejected valid
    answers (257 in 3 000 plans), because a return at a small relative rate is legitimately long. `ramp_bound` closes
    at the real relative rates `r↑ − s` and `r↓ + s`, so it grows exactly where the relative rate is small.
  - The rule was needed once P7 covered ramps. In seed 1, plan 1270 at (30, ×1.25, 2), an offset forces a re-plan
    while the command falls at the full rate 394 W above a −5 W/s ramp. Ruckig answers with a constant 1.37 W/s²
    deceleration, 24 s where `ramp_bound` allows 18.75 s. Rejected, the twin answers in time.
  - Over that seed's first 1 271 plans, 11 answers are rejected, all recovered by the twin, none degraded. Round 13's
    known limit (random plan 70000 + 1269: a return onto a −15.1 W/s ramp answered in 121.1 s, the twin in 61.2 s) is
    closed by the same rule. The plan is pinned.
- **X5, degraded mode.** If the twin is refused too, the easer is **degraded** on that tick:
  - **The command comes to rest smoothly, then holds.** Each degraded tick takes one tick of the closed-form
    time-optimal stop from the state `(y, v, a)`: the jerk-limited change of slope to 0 under `a_max` and `j_max`
    (Biagiotti and Melchiorri 2008, §3.4), the same stop safe braking probes (step 6). At rest it holds. The stop
    cannot be refused, so degraded mode cannot fail.
  - **Ruckig is tried first again on every tick** (with its twin). On the first answer, normal planning resumes from
    the state the stop reached; nothing else is carried over.
  - **A degraded episode is a numerical event, not a fault** (round 18, fix round 2, the owner's ruling of 2026-11-26:
    the honest promise). An episode is a run of consecutive degraded ticks after refusals. Each is logged (start, end,
    the refusals behind it) and counted in the ride's diagnostics, with no rider-facing warning. Every refusal, every
    twin recovery and every degraded tick is counted too.
  - **The status `erg_easer_degraded`** (`ergEaserDegraded`, §7.10.5), shown by the UI as a fault, is raised on a tick
    where (`FaultGate` in the model):
    - the episode in progress has lasted more than **8 ticks (2 s)**, from its 9th tick on; or
    - more than **3 episodes** started within the last **60 s** (240 ticks), this tick included. It stays raised while
      the window holds that many, degraded or not.
    - Why 2 s. Degraded output keeps every safety promise (D1–D5), so the bound is about what the rider notices, not
      safety. An episode of at most 2 s is shorter than the 3 s power average the rider reads (`power_3s`) and
      than the 5 s settle after a landing, so it cannot show as a missed interval or a compliance miss; an episode
      longer than that is a stall the rider feels, and is told about. The fault-free sweeps below have no episode at
      all, so the bound leaves room for numerical events no sweep has found yet without hiding a persistent refusal:
      under a persistent refusal the status rises 2 s after the first refused tick.
    - Why 3 in 60 s. A refusal Ruckig and its twin both give on valid input is rare (none fault-free in the sweeps
      since fix round 2). Four in one minute means the easer keeps failing on this ride, whatever each episode's
      length, and one minute is long enough to span a short interval workout's work and rest blocks. One isolated
      episode never raises the status.
    - A plan, cap or state that is not a number (below) raises the status on every such tick: it is the input's
      fault, not a numerical event, and it is not counted as an episode.
  - **A plan or cap that is not a number** (round 14, f625i: a NaN target held silently with no fault) is degraded
    the same way, with the status raised on every such tick (immediately, not after the episode bound). That covers NaN or ±inf in the line before the clamp (a
    block, an offset), and a NaN or −inf cap. The cuts use the last valid cap, the output stays finite and in
    `[0, max(M, 0)]`, and normal planning resumes on the first tick whose plan is valid again. An infinite target
    would otherwise clamp silently to `M` or 0 W, and a NaN compares false everywhere.
    - **The cap comes first (round 15, f625j).** A valid cap, meaning a number (or +∞ for none, 0 W if below
      0 W), takes effect on the tick it arrives, whatever else is a fault. Round 14 returned from the fault before
      recording the new cap: a cap of 100 W arriving during a NaN offset left the command at 300 W for 62.5 s; with
      an inf offset, 57 s; with a NaN block ahead, 25 s. A NaN or −∞ cap leaves the last valid cap in force, in the
      easer and in the line alike.
    - **A state that is not a number** (a NaN or ±∞ origin, engagement, initial value or slope; round 15) is a fault
      too. It is replaced at rest: its value if that is a number, else the last command sent, else 0 W. The output is
      a number in `[0, max(M, 0)]` on every tick, as §7.10.7's "no NaN or infinity for any input" requires.
    - **The input layer** (round 16, f625k; the rule the Rust port mirrors). Each input has its own validity:
      - the cap is valid if it is a number or +∞ (none), and is 0 W if below 0 W;
      - the ± offset and an engagement are valid if they are finite numbers.

      For several events on one tick, each input takes them in the order they arrive: the **last valid value wins**,
      and **any invalid value raises the fault** on that tick. The fault stays raised while that input's latest value
      is invalid (an invalid value last on the tick, or alone). The easer gets the cap in force and the fault. In
      round 15 it got the tick's last raw cap, so a valid cap followed by a NaN one on the same tick was lost: the
      command held 300 W against `M` = 100 W for 27.5 s. The model tests every order, for the cap, the offset and the
      engagement. The initial cap counts as the first value: an invalid one (NaN or −∞) is a fault from the first
      tick, with no cap known (round 17, pinned).
    - **Degraded mode holds through a valid lower offset while a cap or offset fault persists** (by design; round 17,
      f625l). For example, a NaN cap and a −50 % offset on the same tick: the offset is valid and moves the line, but
      the command keeps degraded mode's stop and hold until a valid cap arrives, so it can stay above the lowered line.
      - The reason: while any input is invalid, the easer does not know the plan it would follow. Planning towards a
        line built on a cap it does not have could raise the load past a cap it no longer knows.
      - The closed-form stop needs no plan, and it never rises above the load being ridden by more than its own
        braking distance (D4).
      - The valid offset is not lost: it is in the line, and it takes effect on the first tick the fault clears.
      - P7 is not promised while degraded; the status `erg_easer_degraded` shows the fault.
  - **A braking trajectory is never refused** (round 18): it is the closed-form stop (step 6). In rounds 13–17, where
    step 6 decided to brake and Ruckig and its twin refused the braking trajectory, the easer degraded into the same
    closed-form stop.
  - **No promise to follow the plan while degraded.** Degraded mode has its own promises (§7.10.6, D1–D5): the limits,
    `[0, M]`, no rise while above the line, the stop's path, and the landing after the recovery.
- *Why it is safe without following the plan.* The state degraded mode starts from was accepted by the planner, and
  the planner accepts a rising state only if the time-optimal stop from it stays at or below the line known ahead (by
  at most ε/2) and a falling one only if that stop stays at or above 0 W (step 6, closed form). Degraded mode *is* that
  stop. So without an unforeseeable event it never passes the line by more than ε/2, never passes 0 W or `M`, and needs
  no cut. Where an unforeseeable event moves the line or the cap under it, the planner's cuts apply as everywhere,
  in their domain (the table below): X2 stops a rise the event put above the line, X3 takes a cap that dropped below
  the command, X4 holds 0 W. Degraded mode adds no cut and no exception of its own.

*Under a persistent refusal from any tick and any state* (Ruckig and its twin refusing every calculation): the command
follows the closed-form stop, then holds, within every limit and `[0, M]`, and never rises while above the line. A
refused rest-to-rest step (the #269 class) is recovered by the twin; if the twin were refused too, the command would
hold at rest where it is. The status is raised from the episode's 9th tick on and stays raised. P4/P7 are not promised
while degraded.

*Termination.* Each re-plan makes at most two calculations (Ruckig, then its twin). Degraded mode is closed form per
tick. No step waits on a later success.

*Probes cannot be refused* (round 11), *and what they vouch for is the probe* (round 18). Since round 18 the brake that
follows a probe is that probe's own profile (step 6), so nothing a probe vouches for runs under other limits. Safe
braking's stop (step 6), the floor check against 0 W and the lead's timing
(step 3) use the closed-form profile, not Ruckig, so no probe refusal exists. Before round 11 they were Ruckig
calculations, and a refused one counted as "not safe": one forced probe refusal mid-fall made the fall to 0 W take
15.75 s against P7's 13.75 s.

*Rounding at `[0, M]`* (round 12). Ruckig's own landings on `M` and 0 W can end one ulp outside them
(2 000.000 000 000 000 2 W at `M = 2 000 W`, −4·10⁻¹⁴ W at 0 W; five plans in 5 × 20 000). A landing within
`ROUND_SNAP` = 10⁻⁹ W outside `[0, M]` is floating-point rounding: it is snapped to the bound, not cut. Since round 12
the model tests X2–X4's domain on every cut tick, not only where the cut breaks the curvature or jerk band.

*What round 13 deletes.* The clamp chain (ros2_control's `SpeedLimiter`, its shaped reference, its rate history and
hand-off), the continuation of the trajectory in force (`N_ERRORS`), the off-plan lead gate, `fallback_bound` and
`CHAIN_C`, `refusal_excess`, and X5f with `X5F_JERK`. The lead's gate is round 11's again: a lead into a vertex where
the slope falls starts only from on the line (within ε). `ROUND_SNAP` stays: it is the planner's.

*The target velocity is kept strictly inside its limits* (by `2⁻²⁰·max(1, |limit|)`; track 2 round 8). Ruckig 0.19.4
segfaults on a target velocity exactly at `max_velocity` from some states: current (554.15625, 0.9375, 3.75), target
(614, 30, 0), limits 30 / −120, ±15, 7.5. One ulp inside it calculates. A chase at exactly the rate was such a target
(since fix round 2 the chase is closed form). The input is in the upstream draft, and #620 tests `rsruckig` on it.

*Ruckig is never called with the current velocity on a velocity limit* (round 18, fix round 2). Ruckig 0.19.4 also
segfaults on a *current* velocity exactly at `max_velocity`: the falsifier of PR #712 found it in step 6's meet below a
falling line at (50, ×4, 2.75), in the frame of a −33.33 W/s line: current (−160.41668156786292, 83.33333333333334, 0)
with `max_velocity` 83.33333333333334, target (0, 33.33, 0), limits −166.67, ±36.36, 26.45 (exit 139; the plan
`[8 ticks 100 → 233.3 W, 60 ticks 500 → 0 W, 40 ticks at 0 W]` with no event). It is pre-existing (dev at af6b8c9
too). One ulp (1.4·10⁻¹⁴) and 3.4·10⁻¹⁴ below the limit still crash; 3.3·10⁻¹² below calculates.
- Moving the current velocity 2⁻²⁰ inside its limit (the target's guard) fixes the crash but breaks P3: the sampled
  trajectory starts from a velocity the command does not have, a jerk up to 2·10⁻³ over `j_max` in 0.3 % of the
  band plans. The state is never moved.
- Instead, a calculation whose current velocity in the frame is within half a twin margin of either limit
  (`TWIN·max(1, |limit|)/2`) is given to the twin alone. The twin's limits are a twin margin inside, so for the twin
  that velocity is at least half a margin *outside* its limit, which Ruckig handles by braking into the limits under
  its tighter `a_max` and `j_max` (P3 holds). The input above, so routed, calculates (6.88 s). Its answer is judged
  under the twin's limits, like any twin answer; if the twin refuses, the tick is degraded.
- Such states are common, not rare: a lead from on the line starts at its velocity cap, and a re-plan while cruising
  at the rate starts at the rate. They are counted (`limit_twins`) apart from twin recoveries.
- The input is pinned: the suite fails if it reaches Ruckig at the rider's limits, and the plan above is a golden plan
  with no event, never degraded. The port must test the same input against `rsruckig` (§7.10.10).

*Measured in the model* (`erg_slew.py --report`, round 13):
- the Δ = rise·ease steps over every 35th tuning (1 068 plans): 19 refusals, every one recovered by the twin, never
  degraded; every landing within P4/P7;
- persistent refusal (Ruckig and its twin) at the defaults and the corners, from a step's tick or an offset mid-landing
  (108 runs): degraded from the first refusal on every tick, on the closed-form stop to 10⁻⁶ W, at rest at the end;
- recovery: every grid tuning (204), steps of 2 W, 20 W, rise·ease and 300 W both ways, a re-plan mid-landing refused
  for 4 or 12 ticks (9 792 runs): 9 756 recoveries' landings checked, each within `landing_bound` from the recovery
  tick's state;
- 2 × 300 random plans (round 7's generator; the suite's scheme and the round-7 falsifier's q4v7) with every
  calculation refused from a random tick, and 300 random plans with 20 % of calculations refused (intermittent), the
  twin too: every property holds, P1–P7 outside degraded mode and D1–D5 inside it. The same 300 plans with only the
  first calculation refused: every refusal recovered by the twin, never degraded, P4/P7 everywhere;
- refusal windows of 1–40 ticks in 2 × 300 random plans (the falsifiers' schemes, seeds 56000 + i and 70000 + i), on
  400 planned falls (seeds 121000 + i), and around a cap event (the round-13 falsifier's scheme, seeds 777000 + i,
  400 plans): every property holds;
- the falsifiers' plans of rounds 11–13 run through the twin and degraded mode (f625e–f625g): the 100/400/100 W plan
  with refusals (no cut, never above the plan), the round-6 plans under a cap, the 2 100 W plan onto a −20 W/s ramp,
  every braking plan refused (since round 18 every calculation refused while a rise is in flight: the brake still
  runs, being closed form), the −39.5 and −30 W/s falls with refusal windows over the vertex, random plans
  123000 + 287 and 56000 + 656, 792 and 1227, the fall to 0 W with refusals 120–127 at (10, ×2, 1), the cap events
  777000 + 2717 and 0–119, and the 280/573 W plan falling to 0 W with refusals from tick 16 at (50, ×3, 3) and the
  defaults;
- 5 × 20 000 random plans (seeds 1, 2, 3, 585 and 7; 29.7 M ticks; round 17), each run with the whole suite: every
  property holds on every tick, P7 on every line and X3's floor included (11 928–12 091 downward steps checked per
  run), and all five exit 0. There are 1.02–1.20 % of plans with a refusal or a rejected slow answer (0.73–0.86 % in
  round 16: the meet from below, now aimed one tick early, asks Ruckig more often), and 963–996 per run are recovered
  by the twin, none degraded. Worst cuts: X2 50.0 W/s and X3 10.5 W/s, each in its domain. X4 cuts on no tick: up to round 14 it cut
  1–9 ticks per run (up to 85.7 W/s at 0 W), and those were the cap undershoots round 15 fixes;
- round 13b's sweep of the falsifiers' schemes (f625e–f625g) at scale, 44 880 plans, 0 failing (again in round 14):
  - refusal windows on random plans (3 × 4 000);
  - cap events (6 000) and skips or caps during refusals (4 000);
  - planned falls (2 000) and refusals over a fall's vertex (3 000);
  - intermittent injection (3 000), persistent injection from a random tick (3 000);
  - the lead plans (288) and the deep refusal grid (11 592).

  It first found two plans where `ramp_bound` was too tight (D5 above). Both are fixed and pinned.
- round 18 (PR #693's findings), `erg_slew.py --report` and two longer runs of its generators:
  - the twin answering: 20 000 random plans (round 7's generator with engagements and caps, seed 18585) with 20 %
    of first calculations refused and the twin answering every refusal, 41 550 twin answers. X2–X4 cut only in
    their domain, and every property holds.
    - Two plans degrade, both on a double fault: the injected refusal, then the twin's own answer refused as slow
      from a state on the twin's velocity boundary (`v ± a²/(2j)` within 4·10⁻⁵ W/s of the rate; 18585 + 4677 and
      + 19560). Ruckig's first answer to the same inputs lands in 16.65 s and 22.14 s, within the bound, so neither
      is a fault-free degradation.
    - The suite runs the first 2 000. The same generator on round 17's model fails 7 of the first 2 000 plans (4 X4,
      2 X2 and 1 X3 outside the domain) and degrades 1;
  - fault-free: 50 000 random plans (seed 18001, 14 825 634 ticks) plus the suite's 2 000 (seed 585), never
    degraded (P8) and every property holding. 573 Ruckig refusals or rejected slow answers in 566 plans (1.13 %),
    each recovered by the twin;
  - fix round 1, the falsifier's sweeps on the final model (round 7's generator with engagements and caps, 5 000
    plans per seed), 0 check failures in all of them:
    - the twin answering 20 % of first calculations (seeds 101–110, 50 000 plans), 5 % (201–204, 20 000) and 50 %
      (301–304, 20 000): 212 772 twin answers, X2–X4 cut only in their domain (3 828 X2 and 28 X3 cuts, no X4). 34
      plans degrade (14 at 20 %, 20 at 50 %), each after a slow twin answer (a double fault, counted), none without
      one;
    - fault-free (seeds 1001–1020, 101–110 and 301–304, 170 000 plans): never degraded (P8), and 2 193 refusals or
      slow answers recovered by the twin. The falsifier's three failing plans are among them;
  - the full suite: every check passes. That covers 45 golden plans, the 1 068 Δ = rise·ease steps (19 refusals, all
    recovered by the twin), 9 792 recovery runs, 2 064 P7 plans, the suite's 2 000 twin-answering and 2 000
    fault-free random plans, and 4 836 twin recoveries over the suite (fix round 1's final run, exit 0).
  - fix round 2, on the final model, every run sequential under the host lock, 0 check failures in all of them:
    - the falsifier's band sweep (band.py's generator, slopes at fix round 1's band edge; seeds 501–510 fault free,
      15 000 plans): **0 degraded episodes**, the status never raised. At 047fe9f the same seeds 501–505 had 13–22
      episodes per seed, the longest 54 ticks, and 1–6 plans per seed would have raised the status;
    - with 20 % of first calculations refused and the twin answering (seeds 511–516, 9 000 plans): one episode of
      1 tick;
    - two edge grids (the falsifier's mov.py grid at 1.01–16 band widths, and `landable`'s edge at `b·T` = 0.5–8 ×
      ε/2; 7 tunings, both sides, pieces of 40 and 160 ticks: 5 136 plans each), fault free and with 30 % of first
      calculations refused and the twin answering: 0 episodes;
    - round 7's generator: fault free on seeds 1001–1020, 101–110 and 301–304 (170 000 plans), **0 episodes**, the
      status never raised, 2 140 twin recoveries; with the twin answering 20 % (101–110, 50 000 plans), 5 %
      (201–204, 20 000) and 50 % (301–304, 20 000): 34 episodes in all, **the longest 1 tick**, the status never
      raised, 178 465 twin answers, X2–X4 only in their domain (3 825 X2, 28 X3, no X4);
    - the full suite (`--report`, exit 0): 49 golden plans, 3 068 fault-free plans held to P8 with 0 episodes, and
      11 511 episodes elsewhere (persistent and injected refusals), on which D1–D5 and the fault gate are checked;
    - **the longest fault-free episode over every sweep: 0 ticks** (none occurred); the longest under injected
      refusals with the twin answering: 1 tick.

*`rsruckig`* (read, not built): `lib/src/rsruckig/position_third_step1.rs` filters the same roots strictly, at lines
487, 535 and 575 (`if t < t_min_… || t > t_max_… { continue; }`), the lines #270 changes upstream. So the port
presumably shares #269. #620's first test is the bare input against `rsruckig`, and if it is refused, #620 ports #270.
The twin and degraded mode do not depend on either fix.

*Upstream report.* A draft is in PR #625's body, for the owner to decide whether to file it: the bare input and the
sweep's pattern, the slower answer, and the segfault input, as a comment on #269.

**The remaining exceptions.** The rate (P2) holds on every tick. The acceleration limit and the jerk limit (P3) hold on
every tick, judged on the **sent positions**' finite differences (slope, curvature, jerk), except where one of these
cuts breaks them. Each cut is allowed only in its domain and within its bound, and the model fails otherwise:

| | Domain (anywhere else the model fails) | Bound on the slope change | Worst seen (round 15, 5 × 20 000 plans) | Why it is safe |
|---|---|---|---|---|
| X2 | Only while an **unforeseeable event** (skip, ±, coach, cap, engagement) is pending, until the command is next on the line and moving with it (round 11: no longer while only a Ruckig error is; round 13: degraded mode admits none of its own) | `r↑ + a_max·Δt` | 50.0 W/s | It only stops a rise; continuing would raise the load above a plan that was just lowered (P5) |
| X3 | The same | a position step down to `M`; the slope changes by at most `max(r↑, r↓) + a_max·Δt` (round 15: the command keeps only the falling slope it can still stop on the line at or below `M`, so it settles at `M`; round 16: and no negative curvature once the slope is reduced, checked: after X3 the command never falls below the line it capped at the cut, `min(line, M)`, by more than ε, until it has landed on the line, within ε and moving with it (round 17: passing through the line within ε is not landing), or an event; a lead into the line ahead excepted) | 10.5 W/s | The cap is a limit; it only lowers the load, and never below the line it caps |
| X4 | The same | `r↓ + a_max·Δt` | none (round 14: 85.7 W/s at 0 W, a cap undershoot round 15 removes) | Nothing is below 0 W, and there is no load to feel at 0 W |

**No corner is left in event-free riding:** X2, X3 and X4 never break the band without an unforeseeable event (round
11: a Ruckig error alone no longer admits them), and the model fails if one does. That covers:
- every vertex: a ramp's start or end, ramp to ramp (1 421 slope pairs over the defaults and the bound corners, within,
  at and beyond the rates), and the clamp;
- every jump;
- every short block followed by a lower one;
- every engagement.

**Figures** (defaults unless named; `erg_slew.py --report`). On the line after a jump onto a held line:

| Jump | Rising | Falling |
|---|---|---|
| 20 W (150 ↔ 170) | 2.5 s | 2.5 s |
| 83 W (137 ↔ 220) | 5.5 s | 4.5 s |
| 150 W (100 ↔ 250) | 8.75 s | 6.0 s |
| 300 W (100 ↔ 400) | 16.25 s | 9.75 s |
| engagement 0 → 137 W, 0 → 250 W | 8.25 s, 13.75 s | — |

- **Durations.** A rise from rest lands within `Δ/r↑ + τ`. A fall is at or below the line within `Δ/r↓ + τ·(1 + f)/2`.
  Over 3 000 held-line cases across the tuning grid, the largest excess over these was −0.21 s and +0.01 s, against
  0.75 s allowed (P4, P7).
- **The owner's case.** A ramp 100 → 180 W over 60 s, then a 220 W block, lands 3.25 s after the boundary.
- **Steep ramps.** 100 → 400 W over 10 s lands 16.5 s after its start, with slopes 0…20 W/s. 400 → 100 W over 5 s
  lands 10.0 s after its start, with slopes −40…0 W/s.
- **First second.** The first second of an engagement adds 3.33 W (`j_max·t³/6` with t = 1 s), and 25.0 W at rise 50
  and ease 1. Round 3's figures were 6.25 W and 31.25 W; today's soft start adds 27 W.
- **Ramps within the rates** are followed with both corners eased:

  | Ramp | Off-line ticks | Excluded seconds | Largest gap |
  |---|---|---|---|
  | 100 → 400 W over 60 s (5 W/s) | 6 | 2 | 2.35 W |
  | 50 → 150 W over 30 s | 4 | 2 | 1.25 W |
  | 100 → 400 W over 120 s | 3 | 1 | 0.83 W |
  | 300 → 100 W over 60 s | 0 | 0 | 0.23 W |

  - A rising ramp's start lags below the line: the S-curve starts on the vertex's tick, with no lead into a rise.
  - Its end is led, and so is a falling ramp's start, so the falling ramp has no off-line tick.
  - Round 3 had no off-line tick, but it took the corners un-eased (its X1).
  - A ramp at the rider's rate (100 → 300 W over 10 s) is chased, and lags up to 20 W.

#### 7.10.3 The soft start is the easer's engagement

An ERG (re-)engagement (item 5: ride start, resume from a user pause, leaving a release, leaving `Free`/`Sim`, a new
link epoch) starts the easer from `(y, v, a) = (origin, 0, 0)`. `origin` is item 5's 3 s power at the epoch's first
pedalling sample (0 W without a power value), clamped to `[0, M]`.

Everything else of item 5 is unchanged:
- `Erg { 0 }` from the engagement until that sample, so no torque reaches a rider who is not pedalling;
- while samples are missing, the easer holds its state and the last command;
- when samples return, it restarts from the then-current 3 s power;
- all engagement state is reset on every applied link transition and every 8-tick silence;
- pre-loss power is never an origin.

An engagement in the middle of a plan (a reconnect on a ramp, for example) is the same: Ruckig plans from
`(origin, 0, 0)` to the line in force, by the rules of §7.10.2.
- An origin above a falling line is excess while the line falls (P6). At 260 W on a −20 W/s ramp: at most 14.2 W
  above it, on the line after 15.5 s.
- An origin above a rising line comes down and meets it at rest, under step 5, and is tracked from below.

`SOFT_START_TICKS` and the five 1 Hz steps go.

**When it completes.** The engagement (the soft start no longer owed) completes on the tick the command is on the line.
Behind a line the command cannot follow (step 4), it completes on the first tick the command moves towards the line at
the full rate. From then on the chase is settle under item 8 as amended (§7.10.5), not engagement.

It is gentler at the start and longer overall than today's 5 s: 8.25 s from 0 to 137 W, with 3.33 W in the first second.
A block change during an engagement continues it towards the new line, as DESIGN §17.3 5a requires, with no rule of its
own: it is a re-plan.

#### 7.10.4 Settings, defaults, bounds, short blocks

A new tuning group (ADR-0001 §7.2), `Tuning.slew: SlewTuning`, frozen at `ride_load` like `erg`:

| Field (JSON) | Type and grid | Meaning | Default | Bounds |
|---|---|---|---|---|
| `slew.riseWPerS` | integer W/s (`u16`) | rising rate `rise`: Ruckig `max_velocity` | 20 | 5–50 |
| `slew.fallFactor` | number on a 0.25 grid (`f64`) | falling rate = rise × factor: Ruckig `min_velocity` | 2.0 | 1–4 |
| `slew.easeS` | seconds on the 0.25 s grid (`f64`) | ease time `τ`: Ruckig `max_acceleration = 2·rise/τ`, `max_jerk = 4·rise/τ²` | 2.0 | 1–4 |

**Cross-field rule** (`Tuning::validate`): `rise × factor ≥ 20 W/s`, the falling rate's floor. This is what bounds the
time above the plan (§7.10.6). An off-grid factor or ease is refused like any off-grid duration (ADR-0001 §7.2). The
engine never hands Ruckig other limits.

*Evidence and status of the defaults.* The ride of 2026-11-09 (#589: recovery blocks at 137 W, no Bluetooth loss)
shows that the step at the end of the ramp was felt. It does not give the step's size or a rate that would have felt
right: the record has no target column yet (#622), and the NEO's own step response (check 6) is not measured.

**The three defaults are guesses to tune from rides (#624):**
- 20 W/s makes the 83 W step of a recovery-to-work transition a 5.5 s S-curve;
- the factor 2 is the owner's;
- an ease of 2 s spreads each corner over a second of rising and a second of falling acceleration.

The bounds are design choices:
- `rise ≤ 50` and `ease ≥ 1 s` keep every engagement a ramp: the first second adds at most 25 W;
- `rise ≥ 5` and `ease ≤ 4` keep a 300 W rise to about a minute: `300/5 + 4` = 64 s;
- the factor is at least 1, so a fall is never slower than a rise.

*No off switch.* The engagement is the same mechanism and must stay a ramp. A rider who wants crisper steps sets 50 W/s
and 1 s: a 200 W step in about 5 s.

**Short blocks: the rates hold.** The rider's limits are limits (the owner's direction), so a block too short for them
is not reached:
- the command eases towards the block's line for as long as it can;
- before a known lower block it eases out to rest by the boundary (step 6), so a short rep peaks lower than it would
  with an un-eased cut;
- block time is unchanged;
- every tick off the line is settle (§7.10.5), excluded from compliance, not counted as a miss;
- after a boundary onto a held line, the excluded seconds are at most `⌈Δ/r + τ_r + 0.75⌉ + 5` s, with
  `τ_r = τ` rising and `τ·(1 + f)/2` falling: 23 s for a 300 W rise at the defaults;
- the chart draws the hump it will be (DESIGN §19.2).

Figures for 100 ↔ 400 W (the 5th rep's hard block):

| | Defaults (20 W/s, ×2, 2 s) | Fastest (50 W/s, ×4, 1 s) |
|---|---|---|
| 30/30: peak, mean | 400 W, 316 W | 400 W, 366 W |
| 15/15: peak, mean | 360 W, 232 W | 400 W, 332 W |
| 5 s at 600 W after 100 W: peak | 160 W | 300 W |

Whether that is right for short intervals is an owner question (PR #625). The recommendation is:
- keep the limits binding;
- tune the defaults on #624 with a short-interval session too;
- add a compile-time warning in the editor for a block the rider's tuning cannot reach (#627), like the cap warning of
  item 1.

#### 7.10.5 Interactions: block time, compliance, mode changes, status

- **Block time.** Unchanged. The block timer and workout time are the plan's; the eased seconds belong to the block
  they are in. A rise costs the entered block some work, and a fall gives the previous block's load a little longer
  (bounded, §7.10.6). The ease of a jump starts at the event, never before it (item 2's "lead" stays 0). The only
  things done before a known boundary lower the load:
  - the lead into a vertex;
  - the ease-out before a known drop.
- **Compliance (item 8, amended).** It still compares `power_3s` with the rounded plan line (the controlled target). A
  tick is **settle**:
  - when the command is not on the line;
  - for 5 s after it lands following a discontinuity or an engagement.

  These are the new settle (a), (b) and (c), replacing their fixed 5 s and the soft start's "5 s plus 5 s". A second
  with a settle tick is excluded as today (`compliance.rs`: one excluded tick excludes its second). Ramps entered from
  an equal target, at the defaults:

  | Ramp | Round 1 (1 Hz line) | This design |
  |---|---|---|
  | 100 → 400 W over 60 s (5 W/s) | 59 of 60 s excluded | 2 (its eased corners, at most 2.35 W off) |
  | 50 → 150 W over 30 s | 29 of 30 | 2 (1.25 W off) |
  | 300 → 100 W over 60 s | 32 of 60 | 0 |
  | 100 → 400 W over 120 s | 34 of 120 | 1 (0.83 W off) |

  A ramp entered by a jump is settle until it lands, plus 5 s. A ramp the command cannot follow is settle while the
  command is behind it: correct, since the trainer is not asked for the plan the rider limited. Released, paused,
  `suspect` and `not_following` seconds are excluded as before.
- **Mode changes bypass the easer.** A user pause, a §7.4 release, a `Free` or `Sim` block, the ride end (§7.9) and a
  trainer loss are mode changes:
  - `Resistance { pct: 0 }` or `Free` is the desired mode on the tick it is decided, exactly as today;
  - Ruckig is not consulted, its state is dropped, and the return to ERG is an engagement (§7.10.3).

  **A downward step towards a release, a pause or a stop is never delayed by a ramp.** The release criterion is
  unchanged: it reads the last command sent (`Erg` above 0 counts as torque, eased or not), so an ease never hides a
  stall.
- **Skip, edits, ±, coach.** A discontinuity: a re-plan from the current state. An edit that enters ERG from `Free`
  (DESIGN §17.3 5b) is an engagement. A manual − mid-rise stops the rise at once (X2), then eases into the fall.
  Unforeseeable reversals are where X2 remains.
- **Status (#622).**
  - `easingToW`: the rounded plan line while the command is off it, else `null`.
  - `softStartTargetW`: keeps its meaning (an engagement after a recovered loss, until it completes, §7.10.3) and comes
    from the same state.
  - `ergEaserDegraded` (round 13; fix round 2): `true` on a tick the fault gate raises the status (§7.10.2, X5: a
    degraded episode past 2 s, more than 3 episodes in 60 s, or a plan, cap or state that is not a number), else
    `false`. A shorter episode is not shown; it is logged and counted. The UI shows it as a fault, like
    `not_following`, and the log records `erg_easer_degraded` with each degraded run's start, end and the refusals
    behind it. Seconds while degraded are settle, since the command is not on the line.
  - The commanded target is streamed and recorded per second as the metric `target`: W, the last tick of the second,
    `null` outside ERG.
- **Drawing.** The power trace draws the commanded target behind "now", and the predicted trajectory over the known
  plan ahead of it, with the ±5 % band around that line. The strip stays blocks (DESIGN §19).
  - **The core computes the prediction:** it runs the same easer, on a copy of its state, over the plan ahead. It sends
    the result on the ui channel as a per-second polyline on every re-plan (an event, an engagement).
  - So the app needs no port of the easer: #623's TS port is withdrawn.
  - The rejected options were a TS port (a second implementation to keep identical) and a wasm build of `rsruckig` in
    the app (possible, since the port is pure Rust, but a second build and runtime for the same numbers).

#### 7.10.6 Properties and the safety argument

The properties of the easer, for every in-bounds tuning and any plan. #620 tests them word for word as property tests
on `rsruckig`; the model checks them with upstream Ruckig in the loop.
- Every rate, curvature and jerk property is judged on the **sent positions** `y_k`: their first, second and third
  finite differences over Δt. So a cut cannot hide behind the easer's internal state.
- On a cut tick, the slope change must be within that cut's bound and the cut inside its domain.
- A window that contains a cut tick's slope may exceed the band by that cut's own slope change `Δv_c` (the larger of
  the sent slope's and the state's), and by no more:
  - the curvature one tick after the cut by `Δv_c/Δt`;
  - the jerk one and two ticks after by `2·Δv_c/Δt²`.

  A cap drop's position step exempts the windows that contain it, and its slope change is judged by X3's bound
  (round 6: in round 5 any window within two ticks of a cut was excused without a bound).
- **P4/P7 on every plan** (round 6). Wherever a flat piece starts, whether a step, a ramp's end, an event or an
  engagement, the command must reach it within `landing_bound`, if the piece and the plan last that long without a
  further event:
  - from rest: `Δ/r + T_e + 0.75 s`, with `T_e` = τ rising and τ(1 + f)/2 falling;
  - from a moving state, add the time and distance of easing it out: unwinding the curvature `|a|/j`, which adds
    `a²/(2j)` to the slope, then stopping the slope.

  In round 5, P7 was checked only on held-line cases from rest, so a command stuck for 600 s passed.
  Where the easer is degraded in the window (round 13), P4/P7 are not promised; D5 applies from the recovery tick.
- Every tick where Ruckig and its twin refuse a trajectory must be degraded, with its status, and an X4 cut must leave
  no falling slope.
- Every degraded run is checked against the closed-form stop from the state it started from, tick by tick to
  10⁻⁶ W (D4), and every recovery's landing against D5.

The model's runs, with no violation:
- 5 × 20 000 random plans (seeds 585, 7, 1, 2, 3) from round 7's generator, round 12's model (as round 10's): 100 000 plans, 29 721 744 ticks. The plans have 2–8 blocks over
  the tuning grid. They mix steps and ramps within, at and beyond the rates, entered from the line and by jumps, with
  blocks of 0.25–60 s, ± offsets, cap changes, skips and engagements (some mid-plan, some from 0 W). Round 6 adds:
  - grid-exact steps: Δ = rise·ease and its multiples, and levels on the 0.25 W grid;
  - ramps split into blocks of one slope with float noise in the endpoints.

  Round 7 adds:
  - clamp then drop: a block far above any cap, then a fall within one tick;
  - ramps that start at exactly 0 W.
- A persistent refusal (Ruckig and its twin) from a random tick on 2 × 300 random plans (round 7's generator): the
  suite's own scheme and the round-7 falsifier's q4v7 (seeds 31000 + i), degraded mode's promises D1–D5 checked.
- The line's tick-independence and canonical form: 2 000 random plans (round 10).
- The falsifiers' repros run as plans (f625b, f625c, f625d: 38 plans, incl. p3–p6), and track 2's segfault plan.
- Δ = rise·ease steps (1×, 2×, 3×, both directions) over every 35th of the 6 955 valid tunings: 1 068 plans.
- A persistent refusal (every calculation refused, the twin too) on steps at the defaults and the corners, from the
  step's tick or mid-landing: 108 runs. The recovery from degraded mode over every grid tuning: 9 792 runs.
- Split ramps against the single block, tick for tick: 300 plans, difference 0 W.
- Golden traces: Σ y, off-line ticks and settle ticks of 49 plans, pinned, including six degraded ones (three from
  persistent refusals, three planned falls with refusal windows) and round 18's fifteen: PR #693's findings (the
  port's own two plans from its generator, and two analogues), the three plans of round 18's twin run, fix round
  1's three fault-free plans, and fix round 2's four (the current-velocity segfault plan, and three band-edge plans
  that degraded at 047fe9f, one for 54 ticks). They pin what the properties leave free: the
  lead's timing and cap, the chase, the will-rise test, the boundary of `landable`.
  - Fix round 2 re-pinned 15 of them. Ten move by at most 0.02 W in Σ y over their ticks: the chase is the
    closed-form slope change to exactly the rate, where Ruckig's velocity interface aimed 2⁻²⁰ inside it. The
    port's finding-1 plan moves more (Σ y +1.1 W, one more off-line tick, 18 fewer settle ticks): its refused ticks
    261, 381 and 400 now land on other calculations, since the chase makes none. No property changed.
- Ramp-to-ramp vertices: 1 421 slope pairs at the defaults and the 8 bound corners.
- Fault injection: 300 random plans with 20 % of Ruckig calculations forced to fail, the twin too (degraded mode,
  intermittently), and the same plans with the twin answering. Round 18 adds 2 000 random plans of
  round 7's generator with 20 % of first calculations refused and the twin answering: X2–X4 only in their domain.
  Degraded mode may run in both, and its episodes are counted, not failed (fix round 2); D1–D5 hold in them.
  - **"The twin alone never degrades" is no longer a promise** (round 18, fix round 1). Rounds 13–17 failed any
    degraded tick with the twin answering (the `injected` suite, measured on 300 plans). Round 18 counts it instead,
    in both suites, and fails only a degradation without a slow twin answer. The reason: the twin's tightened limits
    carry the velocity boundary too, shifted (the pinned slow-twin input), so a state on the *twin's* boundary with
    the first calculation refused is two faults. Over 20 000 twin-answered plans, 2 degrade so, and Ruckig's first
    answer to each is in time. Fault-free, the promise is P8.
  - Fix round 2 drops the remaining condition (a slow twin answer behind every degradation): the falsifier at 047fe9f
    found twin-answered plans degrading at the band's edge without one. A plan with injected refusals is a fault plan;
    its episodes are counted and the status follows the fault gate.
  - The port must change `intermittent_refusals_keep_every_property_and_the_twin_alone_never_degrades`
    (`slew/tests/props.rs`) to the same rule: count episodes, fail only a broken property (§7.10.10).
- 3 000 held-line cases, and 80 runs at the corners of the bounds.
- Pinned regressions from the falsifications:
  - the bare #269-class input: upstream refuses it;
  - the round-5 stuck steps (233 → 200 W at (11, ×2, 3), its mirror, 275 → 200 W at (20, ×1.25, 3.75)) and the stuck
    mid-plan case. Each must land within P4/P7 (the twin recovering Ruckig's refusals);
  - X5's mechanism: a refusal of Ruckig and its twin is a degraded tick; one refusal is one degraded tick, then
    Ruckig; the twin answering is never degraded;
  - the fault gate (fix round 2): one-tick episodes at ticks 25, 40, 55, 70 and 85 raise the status on ticks 70–279
    (the fourth within 60 s, until the window holds three again); a single one-tick episode raises nothing; under a
    persistent refusal the status rises on the episode's 9th tick; an input that is not a number raises it on every
    such tick and is no episode (NaN offsets on ticks 20, 40, 60, 80: the status on those ticks only);
  - fix round 2: the falsifier's current-velocity segfault input never reaches Ruckig at the rider's limits (the twin
    alone calculates it), and its plan is golden; the band-edge plans (min2, dn, band.py 504 plan 1412), never
    degraded; `landable`'s edge, never refused;
  - the split ramps of round 5's blocker 3;
  - the ramp-to-ramp cuts;
  - the X4 plan;
  - a fall that meets a rising ramp;
  - a cap drop mid-fall;
  - a falling ramp to 0 W, then a jump;
  - a ramp into the cap with every calculation refused from each tick of its approach (rounds 6–17: its braking plan
    refused; since round 18 its brake still runs);
  - PR #693's findings (round 18): the twin answering on a brake's tick at (30, ×3, 1.5) (X2) and (15, ×4, 3) (X4),
    and the fault-free jump up during a fall at (10, ×4, 1.5); and from round 18's twin run, the twin's landing onto
    `M` (X3 at a 10⁻⁶ W cap tolerance) and the twin on ramps near either rate (degraded when judged under the rider's
    limits); each with no cut, never degraded, no slow answer;
  - fix round 1: the port's finding 1 with its own fault-injection draws (its generator and splitmix64 ported:
    round 17's model cuts X4 at tick 404, as the port did), and as refused ticks 261, 381 and 400; the port's
    finding 2; the slopes at r↓ plus noise (seeds 105 and 108) and the lead's handover on the velocity boundary
    (seed 1001), never degraded; the velocity-boundary input refused as slow and answered by the twin;
  - twelve random plans by (seed, plan) that broke an earlier variant of a rule, or that need the hold of step 5 or
    the cap term of step 6. Without either rule, two 20 000-plan seeds fail.
- The figures this section quotes, pinned: a change that moves one fails the model.
- The falsifier's cases:
  - the four ramps, and a ramp at exactly 20 W/s, both corners;
  - skips 100 → 112 W and 300 → 250 W, and a skip mid-rise;
  - an engagement at 260 W on a −20 W/s ramp;
  - 5 s at 400 W, then 150 W; 3 s at 400 W, then 100 W;
  - a manual −10 % mid-rise;
  - a cap drop mid-rise.

The properties:

- **P1 crossing.** The command never moves up past the line (P5). It passes below the line only by easing out of a
  motion it was in when the line moved: below the plan. Otherwise the line passes the command: a jump, or a line
  steeper than the rider's rate.
- **P2 rate.** The sent slope `(y_k − y_{k−1})/Δt` is in `[−r↓, r↑]` on every tick, except X3's position step down to
  a lowered cap. Ruckig's velocity limits; the cuts only move the slope towards 0.
- **P3 ease.** On the sent positions, curvature ≤ `a_max` and jerk ≤ `j_max` on every tick, except where X2–X4 break
  them, each within its domain and bound (§7.10.2's table). No un-eased corner without an unforeseeable event, also
  while degraded.
- **P4 duration.** A rise onto a held line lands within `landing_bound`: `Δ/r↑ + τ + 0.75 s` from rest. This holds
  on every plan whenever the easer is not degraded (the twin recovering Ruckig's refusals); after degraded mode, D5.
- **P5 no rise above the plan.** A command more than ε above the line never rises. No step ends more than ε above the
  line higher than it started.
- **P6 excess and bounds.** `max(0, y − R − ε)` grows only on a tick where the line falls (a downward jump, a falling
  ramp, the clamp), and `0 ≤ y ≤ max(M, 0)` after every tick (round 14: a cap below 0 W is 0 W; round 13 sent `M`,
  since the 0 W cut ran before the cap's).
- **P7 time above the line after a downward step, on every line** (round 14). After a downward step (a skip, ±/coach,
  a cap, or a jump down of the line), a command above the line is at or below it:
  - onto a held line within `landing_bound`, `Δ/r↓ + τ·(1 + f)/2 + 0.75 s` from rest;
  - onto a line of slope `s` strictly within the rates, rising or falling, within `ramp_bound`. It closes the gap at
    the real rate `r↓ + s`, which is never below `r↓ − |s|` and is finite as `s → 0±`.

  The rider or coach lowering the load takes effect in bounded time, whatever the line's slope. This holds on every
  plan whenever the easer is not degraded; after degraded mode, D5. The model checks it on every downward step
  (`check_above`), and a sweep covers slopes from `10⁻⁴` to 0.99 of either rate (2 064 plans).
- **P8 the honest promise without a fault** (round 18; fix round 2, the owner's ruling of 2026-11-26, replacing
  "never degraded without a fault"). On a plan with no fault, meaning no injected refusal and every input valid:
  - every degraded episode is short, at most 8 ticks (2 s), the fault gate's bound (§7.10.2, X5);
  - `erg_easer_degraded` is never raised;
  - degraded output keeps every safety promise: a finite number in `[0, max(M, 0)]`, P7 after it as D5, and D1–D5.

  The model checks it on every fault-free random plan, the Δ = rise·ease steps and the falsifiers' band sweeps
  (`honest()`), and counts the episodes in `--report`; #620 tests it as a property. The sweeps since fix round 2 have
  no fault-free episode at all (the maximum length over every sweep is in the measurements, §7.10.2).
  - Why a brief episode is allowed: Ruckig is a numerical library, and its refusals at a state's numerical edge are
    not provably absent. Fix round 1 promised "never" and the falsifier found the edge moved, not removed (about 1 %
    of the band plans degraded). Fix round 2 removes the cause it found (landable, §7.10.2 step 4; the twin alone on
    a velocity limit) and states what holds if another edge exists: short, safe and counted.
  - Before round 18 "none degraded" was a measurement of the model's generator, not a stated property, and the port's
    generator drew 2 degraded plans in 20 000.

**Degraded mode's own promises** (round 13; §7.10.2, X5). P1–P7 hold whenever the easer is not degraded. While it is
degraded there is no promise to follow the plan, and these hold instead, under any refusal pattern (persistent or
intermittent) from any tick and state:
- **D1 limits.** P2 and P3 on the sent positions, with no cut of degraded mode's own: X2–X4 only in their domain (an
  unforeseeable event), as everywhere.
- **D2 bounds.** `0 ≤ y ≤ max(M, 0)` after every tick.
- **D3 no rise above the line.** A command more than ε above the line never rises (P5), and the excess grows only where
  the line falls (P6).
- **D4 the stop.** From its first tick, the command follows the closed-form time-optimal stop from the state it had
  (so it travels at most that stop's distance, `profile_extrema` of the stop), then holds at rest; until the
  recovery, an unforeseeable event, an engagement or a cut. The status `erg_easer_degraded` follows the fault gate
  (from the episode's 9th tick, or on a recurrence; §7.10.2, X5), and on every tick whose input is not a number.
- **D5 the landing after the recovery.** On the first tick Ruckig (or its twin) answers again, normal planning
  resumes. From the state at that tick, the command is on a held line (a rise) or at or below it (a fall) within
  `landing_bound`, and on a ramp strictly within the rates within `ramp_bound`, if the piece and the plan last that
  long with no further event or degraded tick. `ramp_bound` is the same bound in the line's frame, with three
  differences:
  - the closing rates are the real ones, `r↑ − s` from below and `r↓ + s` from above (round 14; rounds 11–13 used the
    line's own slope above a rising line, since step 5 waited for it, and the bound grew without limit as `s → 0`);
  - the catch-up's rate follows the sign of the gap left once the relative slope is stopped (the slower rate where
    that sign is not known);
  - where the line comes to a command waiting for it (a falling line above it, under safe braking) or the command
    meets it at rest (a rising line, step 5), an overshoot of at most `|s|·T_s/2`, with
    `T_s = |s|/a_max + a_max/j_max`, is closed at the opposite relative rate.

  The stop distance is the exact jerk-limited one, `v·T/2`. Round 13b's sweep found both cases. From rest at a
  16.5 W/s ramp's start, with `r↑` = 20 W/s, the gap opens behind the line and closes at 3.5 W/s. From rest below a
  line falling at 18.7 W/s, with `r↓` = 20 W/s, the line passes the command while it speeds up, and the overshoot
  closes at 1.3 W/s. Both are the planner's time-optimal answer; only the bound was wrong. Both plans are pinned in
  `repros`.

**Claim: no eased target holds the rider above the plan for longer than the documented bound.**

1. *A rise never commands more than the plan.*
   - A rising command never ends a tick more than ε above the line (P5): safe braking (step 6) and the meet above a
     rising line (step 5, which never rises while above it), with X2 where an unforeseeable reversal leaves no room. Degraded mode is the very stop safe
     braking accepted (round 13), so a refusal adds no rise.
   - On the line, it is the line.
   - The lead into a vertex only lowers it.
2. *A fall never commands more than the rider was just riding, and ends in bounded time.*
   - When the line falls below the command, the command never rises (P5), so it stays at or below the load the rider
     was holding. Its excess never grows unless the line keeps falling (P6).
   - Onto a ramp, rising or falling, it is at or below the line within `ramp_bound` (P7, round 14), closing at
     `r↓ + s`.
   - Onto a held line it is at or below the line within `Δ/r↓ + τ·(1 + f)/2 + 0.75 s` (P7). With the bounds
     (`r↓ ≥ 20 W/s`, `τ ≤ 4 s`, `f ≤ 4`), that is at most `Δ/20 + 10.75 s`. For a 300 W drop the bound is 11.25 s at the
     defaults, and the model's trace takes 9.75 s.
   - Behind a falling ramp steeper than `r↓`, the command eases into `r↓` and falls at it, never above the load at the
     descent's start.
3. *The cap is never exceeded:* the cap is applied before and after every tick (X3, P6).
4. *Stopping never waits.* Pause, release, end and every non-ERG block are mode changes sent on the tick they are
   decided (§7.10.5); ride end keeps §7.9 unchanged. A fading rider in a slow descent is released by §7.4 exactly as
   under a held target, since the release reads the last command.
5. *Engagement adds no torque before pedalling:* the `Erg { 0 }` hold and the origin rules of item 5 are unchanged,
   and Ruckig starts at the origin at rest.

Against today, the change is a bounded extension of the previous block's load on a fall (item 2), and a slower rise.
The rider was riding the higher load the moment before, it only decreases, and every exit is immediate. The cost of
slow limits falls on the plan (short reps not reached), never on the rider's safety. The owner question of §7.10.4 is
about the workout, not the rider.

#### 7.10.7 What the safety falsifier must probe (#621)

1. **Stop paths.** Every path to `Resistance { 0 }` or `Free`, mid-ease and mid-engagement (pause, release, end,
   symptom stop, a `Free` block, a trainer loss):
   - the mode is desired on the same tick;
   - no later `Erg` write overtakes it (the newest mode wins the `control` slot, §4.4; the end mode ordering of §7.9).
2. **Reversals.** A skip into a lower block, a manual −, a coach decrease mid-rise, a jump down onto a rising ramp, a
   short block followed by a lower one. The command never rises while above the line. X2 appears only where an
   unforeseeable event leaves no room, within its bound.
3. **Caps.** A cap that appears or drops mid-ease or mid-ramp: the command is at or below it on that tick.
4. **Engagement:**
   - no torque before the first pedalling sample;
   - no origin from an old epoch;
   - a link epoch mid-ease resets the state;
   - a release during an engagement still fires on its dwell;
   - an engagement mid-plan above a falling line and below a rising one;
   - completion behind a line the command cannot follow.
5. **The properties at the bounds.** P1–P8, D1–D5 and the bounds of X2–X4 at the corners of the bounds. `validate` refuses a
   falling rate under 20 W/s, and an off-grid factor or ease. The engine passes Ruckig exactly the mapped limits.
6. **Ruckig in the loop:**
   - re-plan only on a change, with no `calculate` call on an unchanged input;
   - a forced Ruckig error is retried by the twin on the same tick (every limit tightened by 2⁻²⁰·max(1, |limit|));
     fault injection fails the twin as well, so degraded mode runs; each refusal, twin recovery and degraded tick
     records its diagnostic, and `erg_easer_degraded` follows the fault gate (an episode past 8 ticks, more than 3
     episodes in 60 s, an input that is not a number; fix round 2);
   - degraded mode under persistent and intermittent refusals from any tick and state: D1–D5 (the stop to 10⁻⁶ W,
     the landing from the recovery tick), no cut of its own; refusal windows of 1–40 ticks anywhere in a plan, at
     planned falls and around cap events, break no property;
   - the probes (the stop, the floor, the lead's timing) are closed form, and so are the brake and the hold, so a
     brake is never refused (round 18);
   - an answer slower than `answer_bound` onto a held line is not accepted, from Ruckig or its twin, and a
     time-optimal answer is never refused (round 18: finding 2's input accepted; `feasible_landing ≤ landing_bound`
     where the stop does not pass the line);
   - with 20 % of first calculations refused and the twin answering, X2–X4 cut only in their domain (round 18,
     finding 1), and a fault-free plan keeps the honest promise (P8: every episode at most 8 ticks, the status never
     raised; fix round 2);
   - a piece that is not landable is chased; the edge of `landable` (`b·T` just above and below ε/2) from moving
     states is never refused (fix round 2);
   - the bare #269-class input (§7.10.2, X5) against `rsruckig`: refused as given, calculated by the twin (port
     pantor/ruckig#270 if `rsruckig` refuses the twin too);
   - the segfault input of §7.10.2 against `rsruckig`: no panic, no hang;
   - the current-velocity segfault input of §7.10.2 (fix round 2): never passed to Ruckig at the rider's limits (the
     twin alone), and against `rsruckig` directly: no panic, no hang;
   - the line returned for tick `k` is the same whichever tick asks;
   - no NaN or infinity for any input;
   - the golden vectors agree with `erg_slew.py` within 1e-6.
7. **Following and writer.** Per-tick updates keep a healthy trainer `following` (the executable model, `just model`).
   The writer still serves the reserved poll on time during a long ramp (§4.4).
8. **Compliance.** Settle never ends before the command lands. An off-line tick is never counted, so a steep ramp, an
   eased corner or an unreached short block is excluded, never counted as a miss.
9. **Mutation.** Deleting or breaking any rule of §7.10.2 must fail the property tests, as it fails the model:
   `just slew-mutants` (`docs/adr/models/erg_slew_mutants.py`) breaks each rule in turn and requires a non-zero exit
   from the model. Round 17 has 99 mutants, all killed, and one shown equivalent: track 1's planning rules; round 7's falsifier survivors (the snap
   threshold, no merge after the clamp, the raw join tolerance, the post-clamp join ignoring the raw join, and drop
   before merge); the closed-form helpers (`profile_extrema` with one root, `profile_at` without its constant-slope
   tail, the stop without its jerk ramp-down, safe braking's slack ε instead of ε/2), the lead's timing without the
   curvature, the cut domains tested outside the band only, no rounding snap at `M` or at 0 W, a slower answer
   accepted, the target velocity at its limit; and round 13's: no twin, the twin's limits not tightened, widened, or
   its jerk kept, `TWIN` 2⁻¹⁰, a slow twin answer accepted, injection sparing the twin, a twin recovery not counted,
   the lead from any distance below the line (round 12's off-plan gate), the pre-step X3 skipped while degraded,
   degraded mode as an instant stop, keeping its slope, without the jerk limit, keeping the trajectory in force, not
   raising its status, never returning to Ruckig, or passed through safe braking, a refused braking plan letting the
   step stand or not degrading, and the checks of D4 and D5 loosened. A degraded step passed through safe braking
   breaks no property: its braking plan, if Ruckig answers it, is the same stop. But it outlives the degraded tick, so
   the next tick holds instead of planning. A repro kills it (injected#7, the skip at tick 51: the command falls on
   tick 52, the first tick Ruckig answers). The equivalent mutant, a refused braking plan still braking, removed
   `self.braking = False` from a branch that runs only with `braking` already False (1 869 entries over 2 881
   fault-injected plans, `braking` True on none, traces identical to 0 W). The no-op assignment is deleted, and the
   runner lists the mutant as equivalent instead of running it.
   - Round 14 adds:
     - step 5 holding above a rising line (rounds 1–13), the meet landing with the line's slope, and the meet's end
       riding the line;
     - a ±inf target or a NaN or −inf cap not a fault, and the cap not floored at 0 W in the easer or in the line;
     - the status never cleared, and `ramp_bound` with `delta > 0` for the gap after the stop (the falsifier's two
       survivors) or with round 13's rates;
     - slow answers on ramp frames accepted, and P7 on ramps or the state check not run.
   - The meet's end is pinned directly: sampled past its duration, it holds at rest where it met the line. The
     ramp_bound rules are pinned against their formula.
   - Round 15 adds:
     - a valid cap ignored while the plan is not a number (round 14's bug);
     - a state that is not a number passed on, and an infinite origin clamped to `M`;
     - X3 keeping the full falling slope (rounds 11–14) and X3's bound at `r↑ + a_max·Δt`;
     - the line's cap NaN after a NaN cap.
   - The pre-step X3 skipped while degraded (E21) survived round 15's first run: X3 after the step also caps, at
     rest. A repro now asserts the documented rule: the stop continues falling from the cut state.
   - Round 16 adds:
     - the easer losing a valid cap to a later invalid one on the same tick (round 15's bug), no fault for an
       invalid value on a tick, and no persisting fault;
     - no meet from below a falling line;
     - X3 keeping a negative curvature (K12), the last command never recorded (K6), X3's bound doubled (K11), and
       X3's floor not checked;
     - the fault branch applying no cap.
   - Round 17 adds the meet meeting the line itself (round 16), X3's floor checked only until the command is within ε
     of the line, and an invalid initial cap not a fault. X3's floor self-test runs K12's own cut through `check()`.
   - Round 18 adds a stop calculated by Ruckig and its twin (rounds 4–17), slow answers judged against
     `landing_bound` (rounds 13–17), `feasible_landing` moving in Δ's direction instead of the gap's, the twin's answer
     judged under the rider's limits, and safe braking passing `M` by 10⁻⁶ W. It deletes the two mutants of a refused
     braking plan and the equivalent one, whose code is gone (a brake cannot be refused): 102 mutants. Fix round 1
     adds `trackable` up to the rate itself, the lead and the line keyed apart, and `answer_bound` as the larger of
     the two bounds: 105 mutants. Fix round 1 ran the unmutated model and 8 mutants (its 3, and the 5 whose rules it
     touched: the lead, `trackable` at the rate, and the three slow-answer mutants) one at a time (66 min): the model
     passes and all 8 are killed. The rest are #711. The runner takes `--jobs` and `--only`, so it can run one mutant at a time on a shared
     host. Round 18 ran the unmutated model and its 8 new or changed mutants one at a time (`--random 400 --jobs 1`,
     67 min): the model passes and all 8 are killed. The cap tolerance mutant is killed by 18585 + 12602, the twin's
     limits by 18585 + 16175 and + 1882, and the brake through Ruckig by 927 failures, X2 and X4 outside the domain
     among them. The other 94 were not re-run (about 11 h on one core of the shared host): #711.
   - Fix round 2 replaces the two `trackable` mutants with three of `landable` (at exactly the rate, up to the rate
     itself, and fix round 1's band instead of the budget over the piece), changes the texts of five whose code it
     touched (the meet's and the lead's predicate, the hold at 2ε, no twin, a twin's answer not counted), and adds
     seven: the status on every degraded tick (rounds 13–18), never for a long episode, no recurrence rule, an input
     that is not a number counted as an episode, the episode bound at 16 ticks, Ruckig called from a state on a
     velocity limit, and the chase through Ruckig: 113 mutants. Fix round 2 ran the unmutated model and those 16 new
     or changed mutants one at a time (`--random 400 --jobs 1`): the model passes and all 16 are killed. The input
     counted as an episode survived the first run; a repro now pins it (NaN offsets on ticks 20, 40, 60 and 80: the
     status on those four ticks only, no episode). Ruckig called on a velocity limit dies of the segfault itself
     (exit −11). The other 97 are #711.
   - Three input-layer mutants, which pass an invalid cap to the easer, are stopped by the easer's input contract
     (an assertion: the cap is a number ≥ 0).
   - The lead's timing from a moving
   state changes traces without breaking a property, so a golden trace drawn from the generators pins it (random
   56000 + 87), and so do degraded traces (three planned falls with refusal windows). #620 runs a
   mutation tool (`cargo mutants`) over `crank_engine::slew` with the same requirement.

#### 7.10.8 HIL Part B checks 6, 7 and 12

`hil_fec` writes its procedures to the trainer itself through `crank-ble`; the engine's policy is not in its path.
The checks measure the trainer, and check 6 measures the trainer's own step response (`t90`), so its steps must stay
raw. **The Part B programs are unchanged**: `PROGRAM_6`, `PROGRAM_9` and `PROGRAM_12` of #521, and #616's check 12
(`Release, SoftStart(200), Wind, Track(0), Release`, ADR-0007 §4), keep their own soft start, ERG 0 W and then six
writes 1 s apart on a line. Today `rider::SOFT_START_STEPS` is derived from the engine's `SOFT_START_TICKS`; #621 makes
it hil_fec's own constant (5) when the engine's goes, so neither the programs nor ADR-0007's tests
(`the_soft_start_is_erg_0_then_six_steps_on_the_line_to_its_target`) change. Check 7 (no keep-alive, from the 150 W
write at the end of that soft start) is unaffected for the same reason. The eased command and the per-tick write rate
are checked on hardware by a new check in #624 (§7.10.1).

#### 7.10.9 Alternatives considered

| Alternative | Why rejected |
|---|---|
| Leave smoothing to the trainer (item 2 as it was) | The owner felt the step on the NEO (#585) |
| Close the loop on measured power (outer PID) | It fights the NEO's own ERG loop through an unmeasured inner response and a lagging page 25, and it raises the command when a rider fades, which is the spiral (§7.10.1) |
| **A hand-written limiter (rounds 1–3)** | Three rounds of formulas each exposed new edges: the rate at `g = 0`, un-eased ramp corners, the model and the ADR disagreeing on skips and mid-plan engagements. The owner decided on a tested library (2026-11-14, round 4) |
| A second-order limiter only (rate and acceleration, round 3) | Its acceleration jumps, and its ramp corners went 0 → 20 W/s in one tick (X1). A third-order trajectory (jerk-limited) eases every corner |
| Ruckig Pro (position limits, tracking, waypoints) | Closed source and paid; position limits only bound a constant, while our plan line moves. The rules of §7.10.2 steps 2–6 give what we need on Community |
| `rsruckig`'s own position limits or `Trackig` | Not upstream's verified algorithms, and not needed: the frame of step 2 turns a ramp into a constant target, and safe braking (step 6) bounds the load against the moving line |
| Re-plan every tick | Ruckig 0.19.4 failed on its own sampled state at a velocity-limit boundary (upstream #269 class); re-planning on a change is the intended online use (step 7) |
| On a Ruckig error, hold the command (round 4's X5) | An instant hold is an un-eased corner. Degraded mode (round 13) holds only after the closed-form jerk-limited stop |
| Round 4's "X2 before the step" | Redundant: deleting it changed no property in any check (§7.10.2 step 8) |
| Use the new piece, extended back a tick, for the step into a vertex (round 4) | Put the command "ahead" of a steeper line: un-eased cuts at ramp-to-ramp vertices (2 701 slope pairs) |
| Round 6's X5 recovery chain: a tightened twin calculation, continuation, a closed-form double-S, a hold (rounds 6–7) | Replaced in round 10 by track 2's fallback (the owner's hybrid): its continuation aimed at a stale line and its closed form's ordering were the round-7 falsifier's blockers 2 and 3. Round 13 brings the twin back, alone, before degraded mode |
| **Rounds 10–12's fallback: continue the trajectory in force for 3 refusals, then a SpeedLimiter-style clamp chain that reproduces the planner (its lead, braking and hand-off) without Ruckig** | Every fix round closed the last finding and opened a new one at the seam: at ec2140b the chain's `[0, M]` clamp at a cap event reached 41× `j_max`, the refusal-excess bound was exceeded (79 W against 46 W), and the off-plan lead fired from any distance (125–193 W below the plan). The owner replaced it with the twin and degraded mode (round 13), which make no promise to follow the plan while Ruckig refuses |
| **Track 2: Ruckig towards the line with relaxed promises (round 8)** | No lead, braking, merge or cuts, only a hard clamp. Measured excess above the plan: 180 W at the defaults (35 W of it a wrong-way rise before a fall), 1 543 W at the worst tuning |
| Track 2 with asymmetric velocity limits and a look-ahead sized to the ease (round 9 spike) | 58 W of excess at the defaults, but about 2.4 M Ruckig refusals per 100 000 plans and landing failures from a 10 s minimum duration; above a rate-only line the floor stays 60–140 W, set by the acceleration and jerk limits. The owner chose the hybrid (round 10) |
| On a persistent Ruckig refusal, continue the trajectory in force (round 5's X5) | A refused rest-to-rest step re-plans from the identical state every tick, so the command stuck (600 s at 233 W for a 200 W block). Round 6 adds the tightened retry and the closed-form double-S, which bound the recovery |
| Perturb the target (not the limits) on a refusal | It moves the command off the plan; tightening the limits keeps the target exact and stays inside the rider's limits |
| Treat slopes 10⁻¹³ apart as a vertex (round 5) | A split ramp became a lead with a velocity cap the state was outside: Ruckig refusals and a 47 W undershoot. Collinear lines are merged (§7.10.2) |
| Per-direction acceleration and jerk limits | A change of direction then changes the limits under a moving state, which made Ruckig fail; one pair for every move (§7.10.2, the mapping) |
| Lead every vertex, or centre every ease on its boundary | It raises the load before the plan does at a rise's start, and it is impossible for a skip, a ±, the coach or an edit. Only vertices where the lead lowers the load are led (step 4) |
| Keep easing through a reversal (no X2) | The command would keep rising after the plan lowered it (P5). Planned reversals are eased out before they happen (step 6); unforeseeable ones keep the cut |
| Ease the clamp at 0 W by going below it | There is nothing below 0 W; safe braking against 0 W (step 6) eases into it |
| Ease mode changes (pause, release, end) | It would delay the stop; stopping resistance must never wait on a ramp |
| A TS port of the easer in the app (#623 as it was) | A second implementation to keep identical with the core. The core sends the predicted trajectory (§7.10.5) |
| `rsruckig` compiled to wasm in the app | Possible (pure Rust), but a second build and runtime for numbers the core already computes |
| Feed the easer a ramp's 1 Hz staircase (round 1) | Every 1 s step became a discontinuity to ease: 59 of 60 s of a 5 W/s ramp were excluded from compliance, contradicting item 8 |
| Compress the ease into a share of short blocks (round 1's κ) | It overrides the rider's rates (κ = 21.6, 432 W/s, for a 5 s block), and the owner's rates are limits |
| Sample a ramp's last tick at its end value, or set `ŝ = 0` on every block's first tick | The ramp reads as steep (20.25 W/s for a 20 W/s ramp), or its end reads as a gap of `ŝ·Δt` (round 3's sampling table) |
| 1 Hz or 2 Hz eased updates | Staircase steps of 20–40 W (or 10–20 W) at the default rates; the writer already caps writes at 4 Hz and coalesces |
| An explicit falling rate instead of a factor | The owner described a factor; with `factor ≥ 1` a fall is never slower than a rise |
| An off switch, or unbounded rates | The engagement is the same mechanism and must stay a ramp |
| Compliance against the commanded (eased) target | The trainer lags an ease, so seconds would miss spuriously; compliance is about the plan |
| Counting off-line seconds against the plan | It punishes the smoothing the rider asked for |
| Stretch the block by the ease | It changes the workout's length and every later block's time |

#### 7.10.10 Implementation plan (sub-issues of #585, in order)

1. **#620** `crank_engine::slew`:
   - the easer of §7.10.2–7.10.3 on `rsruckig` 3.0 (`default-features = false` unless `std` is needed; a new
     dependency, justified here);
   - `SlewTuning` (Default, BOUNDS, validate) and the mapping to Ruckig's limits;
   - X5 as round 13 has it: on a refusal the twin (every limit tightened by 2⁻²⁰·max(1, |limit|)), an answer slower
     than `answer_bound` onto a held line not accepted from either (round 18), then degraded mode (the closed-form stop, then a
     hold; Ruckig first on every tick; the status `erg_easer_degraded`); the target velocity strictly inside its
     limits;
   - a stop (step 6's brake, step 4's hold) as the closed-form stop, never a Ruckig calculation (round 18);
   - round 18's changes the port must follow (PR #712):
     - the closed-form stop for the brake and the hold, and safe braking's tolerance at `M` equal to `ROUND_SNAP`;
     - ~~`trackable` two twin margins inside each rate~~: superseded by fix round 2's `landable` (below);
     - the frame as step 7's key, with the lead's vertex kept apart;
     - `answer_bound = feasible_landing`, the twin's answer judged under the twin's limits;
     - ~~P8 as a property test~~: superseded by fix round 2's honest promise (below);
     - `intermittent_refusals_keep_every_property_and_the_twin_alone_never_degrades` counting a degradation with a
       slow twin answer instead of failing it;
     - `finding_1_…` and `finding_2_…` passing as they are;
     - `fail_brake` removed from the harness and from `erg_slew_vectors.py`, and the golden plans of round 18 written
       to the fixture;
   - fix round 2's changes the port must follow (PR #712; the owner's ruling of 2026-11-26, the architect's option (c)):
     - `landable(s, n)` (`b·n·Δt > ε/2`, `b` the budget on the line's side) instead of `trackable`, on the piece the
       frame belongs to (the next piece for a lead), in step 4, step 5, step 6's meet, the slow-answer rule and the
       P7/D5 checks;
     - the chase as the closed-form slope change (no Ruckig velocity interface);
     - a calculation whose current velocity in the frame is within `TWIN·max(1, |limit|)/2` of a limit goes to the twin
       alone, counted apart; the falsifier's input (§7.10.2) tested against `rsruckig` directly as well, and as the
       golden plan, since `rsruckig` may or may not share the crash;
     - the fault gate (`FaultGate`: 8 ticks, more than 3 episodes in 240 ticks, inputs that are not numbers at once)
       for `ergEaserDegraded`, and the episodes logged and counted;
     - tests to change: the property test asserting P8 as "never degraded without a fault" becomes the honest promise
       (episodes ≤ 8 ticks, the status never raised, degraded output finite and in `[0, max(M, 0)]`);
       `intermittent_refusals_keep_every_property_and_the_twin_alone_never_degrades` counts episodes instead of
       failing on a degradation (with or without a slow twin answer); every test asserting the status on every degraded
       tick (the persistent-refusal and X5 mechanism tests) asserts it from the episode's 9th tick, and on every tick
       of an input that is not a number; a test of the recurrence rule (one-tick episodes at ticks 25, 40, 55, 70, 85:
       the status on ticks 70–279);
     - the golden plans of fix round 2 (the segfault plan, the three band-edge plans) written to the fixture;
   - property tests P1–P8 (not degraded; P8: the honest promise, fix round 2), D1–D5 (degraded, under persistent and intermittent fault injection that
     fails the twin too), the bounds of X2–X4, and the line's tick-independence, over the model's cases and random
     plans;
   - golden vectors that agree with `erg_slew.py` within 1e-6;
   - the bare #269 input and the segfault input against `rsruckig`.

   No wiring.
2. **#621** The ERG policy:
   - evaluates ramps per tick (tick-start sampling, pieces, §7.10.2) and commands the eased target;
   - the soft start becomes the engagement;
   - settle as amended;
   - mode changes bypass the easer;
   - hil_fec gets its own soft-start constant;
   - §4.4.1 classes and the model;
   - FMEA rows, including "Ruckig error" (the twin, then degraded mode) and "eased descent holds load above the plan";
   - golden engine traces (#357);
   - **safety falsifier review** (§7.10.7).
3. **#622** Stream and record the commanded target (`target`), `easingToW`, `ergEaserDegraded`, and the **predicted trajectory** message
   on the ui channel (a per-second polyline sent on every re-plan); bindings.
4. **#623** The app: the power trace draws the recorded target behind "now" and the predicted trajectory ahead. Also
   the TARGET sub-line, the banners (including the degraded-easer fault), and the mock fed from the golden traces
   (#357). No port of the easer.
5. **#624** HIL:
   - eased steps, a long ramp, and page-71 echo latency under per-tick writes on the NEO;
   - owner rides (a steady and a short-interval workout) to tune the defaults;
   - a contradiction amends this section.
6. **#627** (pending the owner's answer on PR #625) An editor warning for a block the rider's tuning cannot reach.
7. **#634** Run the Ruckig-driven model in CI.

The Settings rows (rise, fall factor, ease) are #595, beside the release rows.

## 8. Decision: macOS TCC and the dev-time BLE path

- **App:** a real bundle from day 1: `crank.app` (bundle id `io.github.gerchowl.crank`) with
  `NSBluetoothAlwaysUsageDescription` = "crank connects to your smart trainer and heart-rate strap over
  Bluetooth.", assembled by Nix and signed by `just bundle` on [mac-studio] with the self-signed `nix-tcc`
  identity (ADR-0001 §9.3, #37). TCC keys the grant on the designated requirement (bundle id + signing
  certificate), so the owner grants Bluetooth once and it survives rebuilds; ad-hoc-signed builds lose
  it on every rebuild (`spec/TRAINER-BLE.md`). Developer ID signing is for distribution only (#47).
- **CLI / HIL scripts:** the grant belongs to the terminal app that launched the process (TCC responsible
  process). On [mac-studio], flock panes are denied (responsible process `sshd-keygen-wrapper`), so hardware runs
  go through an Alacritty window: a wrapper script launched with
  `alacritty msg --socket <sock> create-window -e /abs/path/wrapper.sh` that writes its output to a file.
  Nobody modifies TCC settings.
- **Denied or off:** btleplug adapter errors map to `DeviceError::PermissionDenied` / `AdapterUnavailable`
  and reach the UI as `ApiError` with instructions. How btleplug reports CoreBluetooth's *unauthorized*
  state is checked by #43 with the grant revoked (owner step in #44).
- **No BLE in CI:** CI uses `SimTrainer` and `.fecap` replays (§9).

## 9. Decision: hardware-in-the-loop test plan

- **Scripts** in `hil/`: Rust examples over `crank-ble` (`cargo run -p crank-ble --example hil_fec -- <check>`),
  each writing a `.fecap` capture (timestamped raw frames, both directions) and a JSON summary.
- **Captures become fixtures:** each capture is committed under `crates/crank-ble/tests/fixtures/` and
  replayed in CI through `ReplayTrainer`, so every hardware fact stays tested.
- **Session 1 (#44), batched:**
  - Part A, no pedalling (an agent can run it via the Alacritty path while the trainer is powered): checks
    1–4 (checksum, message type, page 71, pages 54/80/81) and the idle notification pattern.
  - Part B, owner, about 20 min of pedalling in one sitting, script-guided with on-screen prompts: checks
    5–9, 11 and 12 (page 25 rate and agreement with 2A63; ERG step response at 90 rpm; cadence steps at
    200 W; keep-alive need; SIM grades; low-cadence stall point; dropout and reconnect; ERG → `Free`
    releases the target).
  - Check 3 also records whether page 71 echoes the command's data bytes (the observation model of §4.4
    relies on it), whether its sequence byte advances (the gated enhancement of §4.4), and the
    distribution of the latency from a desired change, through the writer's slot delay and the control write,
    to the first reply echoing it (end to end). It also checks that SIM replies alternate between pages 50
    and 51, which gives the SIM reply periods behind `T_unknown(c)`. These calibrate the constants of §4.4.1.
  - Check 10 (single central) needs a second central device; done with the owner's phone in the same
    sitting.
  - Results go to `docs/hil/<date>-fec.md`; any contradiction with this ADR amends it before #43 merges.
- Later sessions only when a change touches device behaviour; each is requested as one batch with a time
  estimate.
- **Check 11d** (#801, with §6.1, accepted 2026-12-04): BLE-only drops of 2, 5, 15 and 40 s while pedalling in ERG; decides
  whether the NEO holds its ERG target through such a drop and sets `T_gap_max` (§6.1.6).

## 10. Alternatives considered (summary)

| Decision | Alternative | Why rejected |
|---|---|---|
| btleplug in the Rust core | tauri-plugin-blec, bluest, CoreBluetooth via objc2, Web Bluetooth | §2 |
| Driver = connection factory + channel pair | `async fn` trait methods on a `dyn Trainer` | needs `async_trait` boxing per call and shared mutable access from engine and notification handler; channels match the actor engine |
| FE-C page 25 as telemetry | Cycling Power 2A63 | needs a second subscription and loses the target-limit flags; kept as the HIL-gated alternative |
| Coalescing 4 Hz writer | write on every change | can exceed the trainer's 4 Hz rate and queue stale targets |
| ERG policy in the engine | per-driver ERG logic | would differ per trainer and be untestable without hardware |
| FTMS later (M3) | FTMS first | the NEO has none (`spec/TRAINER-BLE.md`) |

## 11. Consequences

- The NEO works in v1 through one code path (FE-C) that is fully testable in CI via simulator and replays.
- Several codec details rest on a 2015 community copy of the Tacx document and on pycycling; HIL session 1
  (#44) must pass before the FE-C driver (#43) merges. The codec (#42) can be built and property-tested
  first.
- crank holds the trainer exclusively while open; the devices view must make "release" obvious.
- Real-trainer rides cannot fast-forward (ADR-0001 §5).
- Adding FTMS (#45) is a new driver only; engine, ERG policy, UI and storage are unchanged.

## 12. Open questions and follow-ups (filed)

| Item | Issue | Milestone |
|---|---|---|
| `crank-fec` codec + property tests + fuzzing | #42 | M1 |
| `crank-ble`: discovery, pairing memory, FE-C + HRS drivers, reconnect, captures | #43 | M1 |
| HIL session 1: checksum, message type, page 71, rates, ERG response, keep-alive, SIM, stall point, single central, dropout; request current Tacx doc | #44 | M1 |
| `SimTrainer`/`SimHeart` port (with the `shared/` port) | #31 | M1 |
| ERG policy and dropout pause in the engine | #32 | M1 |
| Signed `crank.app` via `just bundle` (`nix-tcc`) | #37 | M1 |
| Developer ID + notarization (distribution) | #47 | M3 |
| FTMS driver | #45 | M3 |
| Windows/Linux BLE behaviour | #41 | M3 |

#23's checklist maps to: Tacx doc → §4.1 + #44; probe script → #44; telemetry source → §5; trait + FE-C
backend + mock → §3, #42, #43, #31; pairing test FE-C vs FTMS → §5 discovery classification.

## 13. References

- Tacx, "FE-C over BLE — Simple how-to for engineers" v1.0.0 (2015), community copy:
  https://github.com/abellono/tacx-ios-bluetooth-example/blob/master/How-to%20FE-C%20over%20BLE%20v1_0_0.pdf
- Garmin Tacx trainer developer page (documentation on request): https://developer.garmin.com/tacx-trainer/
- ANT+ Device Profile — Fitness Equipment, thisisant.com (adopter login; not retrieved):
  https://www.thisisant.com/resources/fitness-equipment-device/
- pycycling, `tacx_trainer_control.py` (FE-C over BLE implementation tested with a NEO):
  https://github.com/zacharyedwardbull/pycycling
- btleplug README: https://github.com/deviceplug/btleplug ; crates.io btleplug 0.13.5 (2026-10-10)
- tauri-plugin-blec README: https://github.com/MnlPhlp/tauri-plugin-blec ; crates.io 0.17.0
- bluest on crates.io: 0.6.9 (2025-06-27)
- MDN, Web Bluetooth API (browser compatibility): https://developer.mozilla.org/en-US/docs/Web/API/Web_Bluetooth_API
- In-repo: `spec/TRAINER-BLE.md`, `shared/src/sim.ts`, `shared/README.md` (compliance definition),
  `spec/knowledge-pack/rules.md`
