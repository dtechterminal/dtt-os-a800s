# Picture quality and bitrate versus heat

Draft, 18 Dec 2026. Question: how do we get better pictures (above all, readable number plates) and a higher bitrate from the A800S without reaching the stock thermal cut-off? Related: PLAN §2, §5 (`recorderd`), §7 budgets, §9 phases; [API.md](../API.md) §5.2 `thermal` and §7 (live view stops at heat step 2); [PHASE0.md](../PHASE0.md) step 6; [a800s-firmware.md](a800s-firmware.md) §Heat.

Each statement is marked:
- **[F]** fact, read from the firmware or a primary source (cited);
- **[I]** inference from that evidence, not yet tested on a camera;
- **[E]** estimate (numbers from engineering judgement or third-party modules). Phase 0/1 measurements replace these.

Vendor files were read outside the repo and nothing was copied in. Paths like `rootfs:/bootconfig/bin/cardv` mean the file inside the partition payload of the firmware image, split with `fwtool split` ([tools/firmware](../../tools/firmware/)) and unpacked with `gzip -dc | cpio` (rootfs) or `unsquashfs` (customer). Addresses are virtual addresses in that ELF, disassembled with `fwtool da` and Apple LLVM `objdump --triple=thumbv7`.

Images compared (see [a800s-firmware.md](a800s-firmware.md#known-images-checked-18-dec-2026)):
- **stock**: 2.2.31ww OTA, PackTime 20260204112820;
- **350d**: custom 2.2.31ww, PackTime 20260824145138.

## 1. Summary

1. **[F] Stock recording is H.265 VBR, not CBR.** Front camera: bitrate cap 30 Mbit/s at 4K and 1600p (6 Mbit/s at 1080p); QP 20–44; GOP 30 (1 s); Main profile; no B-frames. Rear camera: VBR with a 6 Mbit/s cap. All of this is hard-coded in `cardv`; nvconf has no bitrate setting.
2. **[F] 350d changes exactly three encoder values in `cardv`.**
   - Front cap 30 → 50 Mbit/s.
   - Minimum QP 20 → 16 (all channels).
   - Front live (RTSP) stream: 1280×720 at 4 Mbit/s → 1920×1080 at 8 Mbit/s.

   It also adds `-N 1_3` (3DNR level 1 + "HDR type 3, embedded") to the `cardv` command line. The IQ files are byte-identical to stock.
3. **[F] Stock applies the strongest H.265 deblocking to the front channel** (`slice_tc_offset_div2` = `slice_beta_offset_div2` = +6, the maximum the standard allows). This smooths block edges at low bitrate, but at 30–50 Mbit/s it probably also softens fine detail such as plate characters [I]. It costs no heat to change, but only `recorderd` (Phase 2) can change it.
4. **[F] Night exposure is capped at 1/30 s; "night mode" raises the cap to 1/4 s.** `cardv`'s `night` command sets the AE maximum shutter to 33,332 µs (off, the default) or 250,000 µs (on). The 350d example script `autorun_setup.sh` sends `night 1`. A 250 ms exposure smears every moving plate, so **owners should not use night mode while driving** [I].
5. **[F] `VideoQuality` ("Super Fine") and `WNR` do nothing in `cardv`.** Its handlers log "is TBD!".
6. **[F] Phase 1 can already change more than the menu exposes**, without patching `cardv`:
   - the runtime FIFO command `bitrate <channel> <bps>`;
   - picture commands `sha`/`con`/`sat`/`bri`/`ev`/`wb`/`flicker`;
   - `cardv` start options `-N` (3DNR level / HDR type), `-g` (GOP), `-G` (virtual-I interval) and `-I`/`ispapi` (load an ISP API bin);
   - the VENC clock (`/sys/venc/ven_clock`, set by init before `cardv` starts).

   Phase 1 writes the init scripts, so it controls the start options and the clock.
7. **[I] Heat is driven by pixel rate (resolution × fps), the screen, Wi-Fi and the sun much more than by bitrate.**
   - At 4K30 the ISP, 3DNR and encoder move roughly 1–3 GB/s through DDR [E].
   - The finished bitstream is 3.75 MB/s at 30 Mbit/s and 6.25 MB/s at 50 Mbit/s.
   - So 30 → 50 Mbit/s mainly costs SD-card write time and entropy coding. It should be a small step, about 0.1–0.2 W [E], beside about 0.5–1 W for dropping 4K30 to 1080p30 [E].
8. **[F] The sensor driver offers no 2.5K60 or 4K60 mode.** It has linear 4K30/20, 3072×2048/1728, 2944×1656, 2592×1944 and 2560×1440 at 30 fps, and 1080p60. It also has **DOL-HDR** modes, including 4K30. The `cardv` help lists DOL as an HDR type. 350d's "type 3 = embedded" is not DOL, and the IMX415 has no on-sensor HDR merge, so its effect is doubtful [I].
9. **[F] Sun load leaves little headroom when parked.** In a summer study (Vanos et al. 2018), dashboards in sun averaged about 69 °C after one hour and cabin air about 47 °C. Stock powers off at an NTC reading above 84 °C held for about 11 s. A camera in the sun therefore has roughly 15 °C left for self-heating [I]. Parking mode must run at minimum power.
10. **Recommended order** (detail in §4 and §5):
    1. In Phase 1: screen off and Flicker set to the local mains frequency; then a front cap of 40–45 Mbit/s via the FIFO, after the SD test.
    2. Then: GOP 2 s and 3DNR level tested on the bench.
    3. Phase 2: deblocking 0/0, AE maximum shutter of about 1/100 s at night, a plate ROI, AVBR for parking, and heat-step-driven fps, bitrate and NR.

## 2. Today's settings (stock and 350d)

### 2.1 Where they live

| Layer | Location | What |
|---|---|---|
| User settings | nvconf `Camera.Menu.*` (`/config/cgi_config.bin`, defaults from `customer:/wifi/webserver/www/cgi-bin/cgi_config.bin`) + FIFO `MenuSet` | VideoRes, EnCodingFormat, Flicker, VideoClipTime, HDR, WNR, NightMode, Sharpness/Contrast/Saturation/EV/ISO, Timelapse, ParkMonitoring ([camweb/src/settings.rs](../../camweb/src/settings.rs) exposes a subset) |
| Live stream | nvconf `streamer.video.*` (`net_config.bin` default `streamer.video.bitrate=10000000`, H264, 30 fps) | Read by the Config.cgi streamer path; the `cardv` RTSP pipe has its own hard-coded values (below) |
| Encoder parameters | Hard-coded in `rootfs:/bootconfig/bin/cardv` (`cardv_init_videoAudioParam` 0x572a0, `cardvSetVideoRecordPipe` 0x55870, `cardvSetVideoRtspPipe` 0x55a20, `cardvSetVideoSubRecordPipe` 0x55b14, `MI_VideoEncoder::initVideoEncoder` 0x7487c) | Bitrate, RC mode, QP limits, GOP, fps, deblocking, super-frame, reference mode |
| Start options | `rootfs:/bootconfig/demo.sh`: stock `cardv -o -N 1`, 350d `cardv -o -N 1_3` | 3DNR level, HDR type; `-g` GOP, `-G` virtual-I, `-I` ISP API bin are unused |
| Encoder clock | `demo.sh`: `echo 432000000 > /sys/venc/ven_clock`, `echo 324000000 > /sys/venc/ven_clock_2nd` (stock and 350d) | Must be set before the VENC device is created (`mhal.ko`: "no support set clk, pls set before createdev") |
| Image tuning | `rootfs:/bootconfig/iqfile/`: `imx415_iqfile.bin` (iqfile0–3 link to it), `imx415_api.bin`, `isp_api.xml`; `demo.sh` points the ISP at it (`/sys/devices/virtual/mstar/ispmid0/isproot`) | NR3D, NRLuma/Chroma, sharpness, WDR, defog, HDR, AE strategy and limits, shading, a temperature page, day/night IQ mode (page names in `isp_api.xml`). Identical in stock and 350d |
| VENC firmware | `rootfs:/bootconfig/venc_fw/chagall.bin` loaded by `mi_venc.ko` | Closed |

### 2.2 Values

Struct layouts are from SigmaStar's Infinity6E `mi_venc_datatype.h` as published in [OpenIPC/research](https://github.com/OpenIPC/research/tree/master/star/include/infinity6e). The repo is MIT, but the header carries a SigmaStar copyright, so we cite it and do not copy it. `MI_VideoEncoder` copies the 0xC8-byte `CarDVVideoParam` to `this+0x30`. "param+X" below is that struct.

| Parameter | Stock | 350d | Evidence |
|---|---|---|---|
| Front resolution / fps | 3840×2160p30 default; 2848×1600p30, 1920×1080p30 (and 1280×720p30 in `cardv`) | same | `cgi_config.bin` `VideoRes=3840x2160P30`; `g_CardvFps` = 30 (.data 0xcfc24); param+0x90 = 30 |
| Codec | H.265 (`EnCodingFormat=H265`); H.264 option | same | `cgi_config.bin`; codec byte param+0x8c: 0 = H.264, 1 = H.265, 2 = JPEG (initVideoEncoder) |
| Profile | H.265 `u32Profile` = 0 (left zero; Main by SDK convention) [I]; H.264 path sets 1 | same | initVideoEncoder 0x74940ff |
| B-frames / refs | `u32BFrameNum` = 0, `u32RefNum` = 0 for H.265 | same | same |
| Rate control | **H.265 VBR** (`E_MI_VENC_RC_MODE_H265VBR` = 9) because param+0x80 = 1 for every channel; CBR (8) only if it were 0 | same | init 0x572f2 `strb #1,[+0x80]`; initVideoEncoder 0x7497e/0x74be2 |
| Front cap (VBR `u32MaxBitRate`) | **30,000,000** at 4K and 1600p; 6,000,000 at 1080p | **50,000,000** at 4K/1600p; 6 M at 1080p | 0x55932 `movw/movt r2` (stock 0x01C9C380, 350d 0x02FAF080); width ≠ 1920 test at 0x5592a |
| Rear cap | 6,000,000 | same | `cardvSetVideoRecordPipe` case 1 (0x558ac `0x005B8D80`) |
| Front sub-record stream | 1,000,000 | same | `cardvSetVideoSubRecordPipe` (0x000F4240) |
| Front live (RTSP) | max 1280×720, 4,000,000 | max **1920×1080, 8,000,000** | 0x55aa6–0x55ac6 (four patched immediates) |
| Rear live (RTSP) | max 1280×720, 4,000,000 | same | `cardvSetVideoRtspPipe` case 1 |
| Stream buffer (param+0xbc) | 37,500,000 B at 4K (= 10 s at 30 Mbit/s); 7.5 MB at 1080p | unchanged, so it holds about 6 s at 50 Mbit/s [I] | 0x55904; used as an `mma_heap` allocation size at 0x749c2 |
| QP (VBR `u32MaxQp`/`u32MinQp`) | 44 / **20** | 44 / **16** | init 0x572cc–0x5731a (param+0x98..0xa4), patch at 0x572d2 |
| I-frame QP (`u32MaxIQp`/`u32MinIQp`) | 44 / 20 | 44 / 16 | same |
| `s32ChangePos` / `s32IPQPDelta` | 80 / 0 | same | param+0x84 = 80; param+0xa8 not set (array memset to 0) |
| GOP | 30 (1 s at 30 fps) for all 15 channel slots | same | param+0x88 = 30; `cardv_set_videoGop` 0x56f38 overwrites it only with `-g a_b_c` |
| Reference mode | Normal P (`u32Base` 1, `u32Enhance` 0, `bEnablePred` false); virtual-I/LTR only with `-G` | same | initVideoEncoder 0x74c44, log "Set LTR para" |
| Deblocking | **H.265 channel 0 only: idc 0, tc +6, beta +6** | same | `MI_VENC_SetH265Dblk` at 0x74b1c, values at 0x74b12–0x74b18 |
| Super-frame | Re-encode (mode 2); thresholds I ≈ 4.8 × buf, P ≈ 3.2 × buf bits (buf = W×H/2); about 20/13 Mbit at 4K [I] | same | `MI_VENC_SetSuperFrameCfg` 0x74aac |
| RC priority | Frame-bits first (2) | same | `MI_VENC_SetRcPriority` 0x74abc |
| ROI | Not used (`SetRoiCfg` has no direct caller) | same | `objdump` call search |
| 3DNR / HDR | `-N 1`: 3DNR level 1 ("1 set, 8-bit"), HDR off | `-N 1_3`: 3DNR level 1, HDR type 3 (embedded) if allowed by a VIF flag | `cardv` help text; `cardv_set_videoHdr3DNR` 0x570b8 (level 1–7, HDR 1–4 accepted only when a config byte at +0x40 is 0) |
| AE max shutter | 33,332 µs (night off, default); 250,000 µs (night on) | same (350d script turns night on) | `isp_process_cmd` 0x64226 (cmd 0x40A from FIFO `night`) |
| Anti-flicker | Default **60HZ** | 350d script sets 50 Hz | `cgi_config.bin`; `isp_process_cmd` 0x642c2 |
| Sharpness etc. | Sharpness 255, Contrast 50, Saturation 50, Brightness 50, EV0 | Script: Sharpness 128, Contrast 45, Saturation 45, EV −1 (or 200/8/45/−2 in `autorun_camera_settings.sh`) | `cgi_config.bin`; 350d `Scripts/` |
| VideoQuality / WNR | Stored only; handlers are "TBD" | same | `cardv` strings "cardv_cmd_handler_MenuVideoQuality is TBD!", "…WNRMode is TBD!", "TODO set VideoQuality [%s]" |
| Rear input | AHD/TVI 1080p25/30 or 720p25/30, set by the camera on the cable | same | `tp9950_MIPI.ko` mode strings |
| Time-lapse / parking | Lapse folder, "TimeLapse [1/%d] Fps"; rate and bitrate not traced | same | `cardv` strings; measure in Phase 0 (§6) |
| VENC clock | 432 MHz / 324 MHz (2nd) | same | `demo.sh` |

Bits per pixel at the cap: 4K30 at 30 Mbit/s is 0.12 bpp and at 50 Mbit/s 0.20 bpp; 1600p30 at 30 Mbit/s is 0.22 bpp; rear 1080p30 at 6 Mbit/s is 0.10 bpp.

350d's other `cardv` byte changes (0x61476, 0x61580, 0x66f1e, 0x71fec–0x72072) are in `cardv_Font_DrawText`, `OSD_DrawVideoStamp` and `mid_OSD_UpdateTextWidget_Rgn`: the overlay font and logo, not image quality. All 27 changed bytes were accounted for (`cmp -l`).

## 3. What drives heat

| Source | Scales with | Evidence / estimate |
|---|---|---|
| ISP + VPE (scaling, 3DNR) + VIF | Pixel rate of the sensor mode; 3DNR level (reference frames read and written per frame) | [E] A 4K YUV420 frame is 12.4 MB; 3DNR at level 1 (one 8-bit reference) alone moves about 0.75 GB/s at 30 fps, and level 7 (two 12-bit references) about 2–2.5 GB/s. |
| VENC | Pixel rate (motion search, transform, reconstruction, reference fetch); bitrate only through entropy coding | [F] The clock is fixed at 432/324 MHz before `cardv` starts. [F] OpenIPC reports the related SSC338Q encoder tops out at 4K at 20 fps ([OpenIPC SSC338Q page](https://openipc.org/cameras/vendors/sigmastar/socs/ssc338q)). The A800S runs 4K30 + rear 1080p + live/sub streams, so its encoder is near the top of its range [I]. |
| DDR | Sum of the above | [E] 1–3 GB/s at 4K30 with rear; the bitstream (3.75–6.25 MB/s) is under 1% of it. |
| SD card | Bytes written per second and the card's write efficiency | [E] A card writing continuously draws a few hundred mW; going from 30 to 50 Mbit/s front (+6 rear) raises the duty cycle, not the peak. Consumer cards are often rated 0–70 °C, high-endurance cards up to 85 °C (vendor sheets; check the owner's card). |
| Wi-Fi (SSV6006) | Air time: live view, downloads; beaconing when idle | [E] Several hundred mW while streaming. 350d's 1080p/8 Mbit/s live stream also costs VENC time. |
| Screen + backlight | On time and brightness | [E] 0.2–0.5 W inside the case; the cheapest saving. |
| CPU (2× Cortex-A7) | Muxing, UI drawing (software, PLAN §2), ADAS on the IPU when enabled | Phase 0 step 6 measures it. |
| Sensor (IMX415) | Mode: lines per second, ADC bits, lane rate; DOL-HDR roughly doubles readout | [F] Up to 60.3 fps at 12-bit and 90.9 fps at 10-bit, all pixels ([Sony IMX415 flyer](https://www.1stvision.com/cameras/sensor_specs/IMX415-AAQR_Flyer.pdf), © Sony; no power figure given). [E] Third-party IMX415 modules list 0.5–0.7 W *including* their board ([e-con Systems](https://www.e-consystems.com/camera-modules/imx415-sony-starvis-4k-low-light-camera-module.asp)), so the sensor alone is probably 0.2–0.4 W. |
| Sun | Solar gain through the windscreen; no airflow when parked | [F] Parked in sun, 1 h: cabin air ≈ 47 °C, dashboard ≈ 69 °C on average (Vanos et al., *Temperature*, 2018; [ASU summary](https://news.asu.edu/20180516-discoveries-asu-study-hot-cars-can-hit-deadly-temperatures-within-one-hour)). |

What a watt costs [E]: a small plastic case in still air has a thermal resistance of very roughly 15–25 °C/W, so each 0.5 W saved is worth about 8–12 °C. Phase 0 can measure this directly: the NTC steady-state rise per setting change (§6).

Bitrate versus pixel rate [I]: halving the pixel rate (4K30 → 1600p30 is 55%; 4K30 → 4K at 15 fps encode is 50% of the VENC work but the ISP still runs at 30 fps) saves far more than lowering the bitrate cap. Raising the cap is cheap per unit of quality in scenes where the encoder hits it: night, rain, foliage, fast motion. In static scenes VBR does not use the extra bits anyway.

## 4. Quality levers ranked by quality gain per watt

"Phase" says where we can change it first: P1 is stock `cardv` (runtime FIFO, nvconf, start options, init), P2 is `recorderd`. Heat costs are estimates [E] until §6 measures them.

| # | Lever | Quality gain (plates) | Heat cost | Phase | Risk |
|---|---|---|---|---|---|
| 1 | Screen off after 30 s–1 min while driving (`LCDPower`) | none (frees heat budget for the rest) | −0.2–0.5 W | P1 (setting exists) | none |
| 2 | Anti-flicker set to local mains (`Flicker`; stock default 60HZ) | Removes banding under 50 Hz street lighting where mains is 50 Hz | 0 | P1 (setting exists) | none |
| 3 | Night mode **off** while driving (max shutter 1/30 s instead of 1/4 s) | Large: no smearing at night | 0 | P1 (FIFO `night 0`; whether `cardv` reads nvconf `NightMode` at start is not traced) | none |
| 4 | Deblocking tc/beta +6/+6 → 0/0 (or −1/−1) on the front channel | Medium: crisper edges at ≥ 30 Mbit/s | 0 | P2 (or patching `cardv`, which we do not do) | low; A/B on detail versus blocking |
| 5 | AE max shutter ≈ 1/100 s in motion at night (more gain, NR handles noise) | Large for moving plates at night; more noise in still scenes | ≈ 0 (more noise means VBR runs at the cap more) | P2 (`MI_ISP_AE_SetExposureLimit`); P1 only via an ISP API bin (`ispapi`), which needs a SigmaStar tool | medium; tune with A/B |
| 6 | Front cap 30 → 40–50 Mbit/s (VBR) | Medium in motion and noise; none in static scenes | +0.05–0.2 W (SD + entropy) | P1 (FIFO `bitrate <chn> <bps>`; must be re-applied after every `cardv` start; channel id to confirm) | SD throughput and latency, card wear (+67% at 50) |
| 7 | QP floor 20 → 16–18 | Small (only where the scene is easy) | ≈ 0, but more bits in static scenes | P2 | larger files when parked |
| 8 | GOP 1 s → 2 s | Small–medium: fewer 4K I-frames, more bits for P-frames at the same cap | ≈ 0 | P1 (`-g 60_…`) | up to 2 s more lost on a power cut with stock MP4; with fragmented clips (P2) the loss is 1 fragment |
| 9 | Plate ROI: lower-middle band at QP −2…−3 (relative only: "Not Support Abs Roi") | Medium for plates, costs bits elsewhere | 0 | P2 (`MI_VENC_SetRoiCfg`) | needs a calibrated region (mount height) |
| 10 | 3DNR level 1 → 3–7 | Medium at night (less noise → fewer wasted bits) | +DDR traffic: +0.1–0.3 W | P1 (`-N n`) | ghosting on fast motion at high strength; memory |
| 11 | Sharpening down (stock 255) | Less ringing and noise amplification; lets bits go to real detail | ≈ 0 | P1 (FIFO `sha`, nvconf `Sharpness`) | subjective; A/B |
| 12 | Virtual-I / LTR (`-G`) and AVBR (static-scene QP raise) | None while driving; large bitrate cut when parked | − (fewer bits) | P1 `-G`; AVBR P2 | none known |
| 13 | DOL-HDR (sensor DOL modes exist up to 4K30) | Large against headlight glare and tunnel exits | High: sensor readout ×2, ISP front end ×2 [E] +0.3–0.6 W | P2 bench experiment (350d's type 3 is not DOL) | high: motion artefacts, IQ file is linear-only [I], memory |
| 14 | Rear 30 → 25 fps | none–small | −17% rear pixel rate | Set by the AHD camera; P2 can encode at 25 or 15 | low |
| 15 | Front 4K30 → 1600p30 at the same 30 Mbit/s cap | Lower detail at distance, higher bpp | −0.3–0.5 W | P1 (`VideoRes`, restarts the pipeline) | resolution change = short gap |
| 16 | 1080p60 (the only 60 fps sensor mode) | Worse for plates at distance (¼ pixels); better only for close, fast motion | similar pixel rate to 1600p30 | P1 (needs a `cardv` mode; not in VideoRes) | not recommended |
| 17 | Live view 1080p/8 Mbit/s (350d) → 720p/4 Mbit/s (stock) | none for recordings | −VENC load, −Wi-Fi air time | P1 by not using 350d's patched `cardv`; P2 | none |
| 18 | VENC clock below 432 MHz | none (possible frame drops) | − [E] small | P1 init / P2 | frame drops; bench only |
| 19 | H.265 Main10, B-frames | No evidence the I6E VENC supports them (fields exist; `cardv` sets 0) | — | — | skip |

Not worth chasing: `VideoQuality` and `WNR` (no-ops), H.264 (same encoder, worse efficiency), more than 50 Mbit/s before the SD measurements.

## 5. Adaptive policy: tie quality to the heat steps

**Rule (D18, owner):** the rear camera never turns off on its own; heat is handled by lowering bitrate and frame rate on both channels.

Heat steps are API.md §5.2 `thermal.step` 0–3, with thresholds owned by `powerd`. These thresholds are proposals on the NTC value that stock uses (stock cuts off at an NTC above 84 °C held for about 11 s). Calibrate them from Phase 0 curves. Use 3 °C hysteresis and at least 60 s between step changes. Change only what does not interrupt recording until step 3.

| Step (NTC, proposed) | Front | Rear | ISP | Other (API `actions`) |
|---|---|---|---|---|
| 0 normal (< 70 °C) | 4K30 H.265 VBR, cap 45 Mbit/s (50 if the SD test passes), QP 16/18–42, GOP 2 s, deblock 0, plate ROI −2 | 1080p, cap 8 Mbit/s | 3DNR level from the bench test; max shutter 1/100 s at night | Live 720p allowed (≤ 2 viewers); stills every 3 s |
| 1 warm (70–75) | cap 40 | cap 6 | unchanged | `screen_dim` (screen off after 30 s); stills every 5 s |
| 2 hot (76–80) | cap 30 (stock) | cap 6, encode 15 fps | 3DNR to level 1 | `live_off`, `downloads_paused`, Wi-Fi to beacon-only |
| 3 critical (≥ 81) | 4K encode at 15 fps (VENC frame-rate control), or 1600p if that is cooler (measure) | 1080p, cap 4 Mbit/s, encode 15 fps; never off (D18) | lowest NR | `fps_reduced`, `shutdown_pending` at 83 |

Parking (any step): front 1080p or 1600p and rear 1080p, both recording (D18), time-lapse at 1–2 fps or motion-triggered, AVBR or virtual-I with a 10 s or longer GOP, Wi-Fi off, screen off. Above step 2 while parked, drop both channels to their lowest frame rate and bitrate and keep recording; only the hardware cut-off stops the camera.

Phase 1 can do only part of this. Bitrate changes at runtime (FIFO `bitrate`), screen and live view are covered. Fps, ROI, deblocking and NR changes need `recorderd`. Resolution changes in Phase 1 restart the `cardv` pipeline, which leaves a short gap, so use them only at step 3.

## 6. Measurement plan

### 6.1 Additions to Phase 0 step 6 (proposal; `tools/phase0/` belongs to another agent, so it is not edited here)

All additions only **read**, in keeping with the script's `FORBID` list (no FIFO writes, no `echo` into `/proc`).

| Where | Read | Why |
|---|---|---|
| `info` | `/sys/venc/ven_clock`, `/sys/venc/ven_clock_2nd` | Confirm 432/324 MHz |
| `info` | `cat /proc/mi_modules/mi_venc/mi_venc0`, `…/mi_vpe/mi_vpe0`, `…/mi_sys_mma/*` (if present) | Channel attributes, real fps and bitrate, "drop FPS" counters (`mhal.ko` strings), media heap use. Risk: unknown but low; reading a debug dump on a busy media driver could cost a frame, so read it once at the start and once at the end |
| `info` | Extend `nvconf_get.txt` with `EnCodingFormat`, `Flicker`, `HDR`, `WNR`, `Sharpness`, `Contrast`, `Saturation`, `Brightness`, `EV`, `ISO`, `Timelapse`, `ParkMonitoring`, `ADAS`, `PowerOffDelay`; `nvconf get 1 streamer.video.bitrate` | Record the full picture state |
| `info` | `/proc/<cardv pid>/cmdline` (already in `cmdlines.txt`) | `-N` value in use |
| `sample` (every 5 s) | `/sys/class/power_supply/*/uevent` (voltage/current if the IP6303 exposes them), `/sys/class/backlight/*/brightness` | Input power and screen state over time |
| `sample` (every 60 s) | `/proc/interrupts` | The VENC/ISP interrupt counts give frames per second and show drops |
| `sample` (every 60 s) | `ls -le` of the newest file in `Normal/Front`, `Normal/Back` and `Lapse/` | Bitrate actually produced over time |
| `phase0-host` | New `clips DIR` subcommand: per clip, `ffprobe -show_entries format=bit_rate,duration` and `-show_frames -select_streams v -show_entries frame=pkt_size,pict_type,pkt_pts_time`; report Mbit/s, I/P size, GOP, and pts gaps (= dropped frames) | Objective encoder metrics without touching the camera |
| `summary` | NTC slope per 5 min, time to steady state, steady-state ΔT above ambient | Thermal resistance and headroom |

Owner-side, optional:
- an inline USB power meter on the camera's supply, if it is USB (direct watts per setting);
- a stick-on thermometer at the windscreen next to the camera (ambient at the case).

### 6.2 Bench matrix (at home, DC power, no sun, 35 min each)

Change one variable per run against the baseline (stock values, screen on): screen off; front 1600p; 1080p; 350d `cardv` (50 Mbit/s); FIFO `bitrate` 40/50 Mbit/s on stock `cardv`; `-N 1` vs `-N 3` vs `-N 7`; `-g 60`; live view with 1 viewer for 20 min. Record the NTC steady state, CPU idle, SD p95 latency, Mbit/s and dropped frames. That gives a heat cost per lever to replace the [E] values in §4.

### 6.3 Car A/B protocol

- **Route.** A fixed 15–20 min loop with a stretch of known plates: a parked-car street where plates sit at known distances of 5, 10, 15 and 20 m, plus a 50–60 km/h road. The same direction every time.
- **Time.** Same time of day: one day run around noon (sun on the windscreen) and one night run, at least 1 h after sunset, with street lighting.
- **Control.** One variable per pair of runs, alternated A-B-B-A on the same day to cancel weather and traffic. Note the ambient temperature, sun or cloud, and whether the AC was on.
- **Objective metrics.**
  1. **Plate legibility.** For each plate passed, extract the frame where it is largest (and frames at the marked distances). Score as read / partly read / not read, by two people blind to the setting, or with an open-source OCR (for example PaddleOCR or Tesseract). Report the furthest distance with ≥ 80% read.
  2. **Bitrate.** `ffprobe` Mbit/s per clip, and the share of time at the cap.
  3. **Temperature.** NTC curve from the Phase 0 sampler run alongside (`sample 40`); peak and steady state.
  4. **Dropped frames.** From the pts gaps.
- **Accept a change** when legibility improves at equal or lower peak NTC, or the NTC peak drops by ≥ 2 °C with no legibility loss.

## 7. Phase 1 versus Phase 2

**Phase 1 (stock `cardv`, our init and camweb):**
- nvconf + `MenuSet`: VideoRes, EnCodingFormat, Flicker, LCDPower, NightMode, Timelapse, ParkMonitoring, ADAS (already in camweb or one entry away).
- FIFO commands listed in `cardv`'s own help:
  - `bitrate <chn> <bps>` ([F] `MI_VideoEncoder::setBitrate` handles H.264/H.265/JPEG and keeps the value for re-init);
  - `sha`/`con`/`sat`/`bri`/`ev`/`wb`/`flicker`/`night`.

  Low risk; everything reverts on reboot unless also written to nvconf.
- `cardv` start options, because Phase 1 owns the init scripts: `-N` (3DNR), `-g`, `-G`, `-I <bin>_<key>`. Low risk: a bad value fails at start-up, and the next boot with the old line recovers.
- ISP API bin at runtime (`ispapi` command, `MI_ISP_API_CmdLoadBinFile`): [I] the command is registered (string xref at 0x5508a) and the load path exists (0x64120). The difficulty is producing a valid bin, which needs SigmaStar's closed IQ tool. Risk: medium (wrong colour or exposure until reboot).
- IQ file swap (point `isproot` at another directory): same tool problem. Vendor IQ files must never enter the repo. Risk: medium–high (the ISP may fail to start, leaving no recording until the next boot).
- VENC clock at boot: bench only.
- **Not possible without patching `cardv`** (which DTT OS does not do): QP limits, VBR/AVBR/CBR choice, deblocking, ROI, live-stream resolution, super-frame, buffer sizes, AE limits other than the two `night` presets.

**Phase 2 (`recorderd` above the HAL).** The HAL needs these operations so the policy in §5 is possible:
- encoder: RC mode (CBR/VBR/AVBR) with max bitrate, QP min/max (I and P), IPQPDelta, AVBR still-scene parameters; GOP and LTR/virtual-I; deblocking; up to 8 relative-QP ROI rectangles; output frame-rate control; request IDR;
- sensor: fps and mode (`MI_SNR_SetFps`/`SetRes`, including DOL);
- ISP: AE exposure limits, NR3D/NR2D strength, sharpness, WDR/defog, IQ day/night mode;
- encoder clock (only at device creation);
- per-frame stats (bytes, QP, drops) for the heat policy and for `sd.write_latency_ms`.

## 8. Open questions

1. Which `bitrate` channel id is front record (0 is likely: deblocking is applied only to VENC channel 0)? Confirm from the `mi_venc0` dump or `cardv.log` after one FIFO test.
2. Does the stock VBR overshoot the cap, and how often does the front stream sit at it (ffprobe in Phase 0)?
3. The real time-lapse/parking fps and bitrate.
4. Whether 350d's `-N 1_3` enables anything. Check the `cardv.log` line "HDR enable(HDR_type=…)" or "HDR disable" in the Phase 0 `cardv_log`.
5. Which sensor mode 1600p and 1080p use (crop or scale), which changes their heat and sharpness.
6. Valid VENC clock steps and the lowest clock that sustains 4K30 + rear + live without drops.
7. Whether a second process can call `MI_ISP_AE_SetExposureLimit` while `cardv` runs (I6E multi-process MI support). If so, Phase 1 could set a night shutter limit without the IQ tool. Untested; bench only.
8. The thermal resistance (°C/W) of the case on the windscreen mount, and how far the TEMP_R chip temperature leads the NTC.
9. Whether the owner's SD card sustains 7–8 MB/s with p95 write latency under 100 ms at 70 °C, and the card's rated temperature.

## Sources

- Firmware: stock and 350d `FW_DR2800.bin` (see [a800s-firmware.md](a800s-firmware.md)), files and addresses as cited above. Not in the repo.
- 350d: [README](https://github.com/350d/70Mai_A800S_Firmware) and `Scripts/autorun_setup.sh`, `Scripts/autorun_camera_settings.sh` (MIT). Quoted: "Hight quality video compression (50Mbit/s + minQP 16)".
- SigmaStar I6E MI headers in [OpenIPC/research](https://github.com/OpenIPC/research/tree/master/star/include/infinity6e) (repo MIT; headers © SigmaStar): field order and enum values only.
- [OpenIPC SSC338Q page](https://openipc.org/cameras/vendors/sigmastar/socs/ssc338q): encoder limit report for the related chip.
- [Sony IMX415-AAQR flyer](https://www.1stvision.com/cameras/sensor_specs/IMX415-AAQR_Flyer.pdf) (© Sony 2019): frame rates, HDR modes.
- [e-con Systems IMX415 module](https://www.e-consystems.com/camera-modules/imx415-sony-starvis-4k-low-light-camera-module.asp): module power (third party).
- Vanos, Middel, Poletti, Selover, "Evaluating the impact of solar radiation on pediatric heat balance within enclosed, hot vehicles", *Temperature* 2018 ([ASU summary](https://news.asu.edu/20180516-discoveries-asu-study-hot-cars-can-hit-deadly-temperatures-within-one-hour)).
