# Performance: feature parity

This compares our *Performance* section (camera perfd, camweb `/api/v1/performance`, API.md §17,
the phone app) with the user-facing features of the Dragy app. Dragy is named here only to compare
features. Our product, UI, code, colours and look use none of its names, logos or styling.

**How the Dragy column was established.**
- **Confirmed** means it was seen in the Android app's own strings, assets or class names (the
  installed APK, unpacked locally) or on a public store page or official site (see Sources).
- **Inferred** means it was not seen directly, but is implied by related strings, or is
  standard in the category.

**Status words.**
- **Have** means it was already there before this work.
- **Built now** means it was added in this branch.
- **Plan** means it is not built yet.
- **Owner** means it needs an owner decision.

Where it lives:
- *cam* is perfd (perf/), dtt-core (core/src/performance.rs) and camweb;
- *API* is API.md §17;
- *app* is app/ (camera module `dtt.a800s.camera.perf`, screens `dtt.a800s.ui.perf`).

## Summary

42 features in the table (rows can carry more than one status):

| Status | Rows |
|---|---|
| Have: on the camera, in the API and in dtt-core before this branch | 18 |
| Built now | 33 (camera: rows 6, 7, 8, 10, 11; app: the rest) |
| Plan | 6 (rows 24, 28, 35, 36, 38, 42) |
| Owner decision | 3 (leaderboards, social, the weather source for row 28) |

## Table

| # | Feature | Dragy | Status | Where it lives | Notes / plan |
|---|---|---|---|---|---|
| 1 | Acceleration presets 0–60 mph, 0–100 km/h | Confirmed (test-mode strings) | Have (cam, API); Built now (app picker) | cam `core::performance::preset`; app `PerfCatalog`, `PerfTestsScreen` | Camera presets `0_100_kmh`, `0_60_mph` |
| 2 | More speed ranges: 0–30/100/130 mph, 60–130, 100–150 mph, 0–160/200 km/h, 100–200, 200–250/300 km/h | Confirmed | Built now (app catalogue, as custom tests) | app `PerfCatalog.ALL` | Camera caps custom ends at 300 km/h. 200–300 km/h is in the custom builder |
| 3 | Custom speed range (start and end, in the user's unit) | Confirmed ("Ending speed must be different…") | Have (cam/API custom setup); Built now (app builder with the same rules) | API §17.3; app `PerfMath.validate`, `CustomBuilder` | The phone says why before the camera does; the messages match core |
| 4 | Braking 60–0 mph, 100–0 km/h | Confirmed | Have (cam, API); Built now (app) | perfd decel; app catalogue | MFDD and stopping distance shown |
| 5 | Custom braking range; start on brake (accelerometer) trigger | Inferred (braking modes confirmed; trigger not seen) | Have (cam `trigger: accel`); Built now (app switch and g) | API §17.3 | — |
| 6 | Distance tests: 60 ft, 1/8, 1/4, 1/2, 1 mile; 0–200/400/800/1000 m | Confirmed (all in test-mode strings; 1000 m inferred) | **Built now (cam)**: `end_distance_m`, 10–3000 m, standing only; Built now (app) | core `TestSetup.end_distance_m`, perf/src/run.rs; app catalogue | Previously the camera timed only speed ranges |
| 7 | Custom distance | Confirmed ("Ending distance must be greater…") | Built now (cam, app) | as above | m or ft by unit |
| 8 | Trap speed at the end of a distance run | Inferred (standard on timeslips) | **Built now (cam)** `trap_speed_mps` | perf/src/engine.rs; API §17.6 | — |
| 9 | Drag-strip timeslip (60 ft, 330 ft, 1/8, 1000 ft, 1/4 with speeds) | Inferred | Built now (app, from the trace) | app `PerfMath.distanceSplits`, result screen | — |
| 10 | Rollout (1 ft) | Confirmed ("distance mode subtracts 1 ft") | Have (cam, speed tests); **Built now (cam)** for distance tests; app switch | perf/src/run.rs | Timing starts once the first foot is covered |
| 11 | Slope / grade measured, run flagged | Confirmed (`getHighDifference`: slope % or height) | **Built now (cam)** `elevation_change_m`, `slope_pct` from GPS altitude; app flag with a limit | perf/src/grade.rs; app result screen | Averaged over 0.5 s at each end; ≥10 m runs |
| 12 | Slope correction (level-road estimate) | Confirmed in the third-party app that works with Dragy hardware; not in Dragy's strings | Built now (app) | app `PerfMath.levelTime/levelDistance` | Shown as an estimate; the measured time never changes |
| 13 | Valid / invalid result, GPS quality | Confirmed ("Valid/Invalid", valid-score setting, "Low Satellites") | Have (cam §17.4 grade + notes); Built now (app badge and words) | API §17.4; app `PerfFormat.quality`, `PerfMath.noteText` | Our grade is good/fair/poor with reasons |
| 14 | Live speedometer, max/average/trip, reset | Confirmed (speed display) | Have (cam samples); Built now (app dashboard) | API §17.2; app `PerformanceScreen` | — |
| 15 | G-meter | Confirmed ("Acceleration" g charts) | Have (cam `g_long`/`g_lat`); Built now (app friction circle, peak) | app `GCircle` | — |
| 16 | HUD (mirrored speed for windscreen) | Inferred (not seen) | Built now (app: mirror switch) | app dashboard | — |
| 17 | Arm / ready / go states | Confirmed (test flow) | Have (cam states, camera wording); Built now (app pill in §17.4 colours) | API §17.1, §17.4 | Same words as the camera screen |
| 18 | GPS status (satellites, rate, fix) | Confirmed | Have (cam); Built now (app chip) | API §17.1 | — |
| 19 | GNSS constellation setting | Inferred (hardware settings) | Have (cam §17.7); Built now (app menu) | API §17.7 | — |
| 20 | Run history list | Confirmed | Have (cam results, paging); Built now (app history, filters, live refresh) | API §17.6; app `PerfHistoryScreen` | Stored on the camera's card |
| 21 | Graphs (speed–time, speed–distance, g) | Confirmed (highcharts.js, "Acceleration") | Built now (app) | app `LineChart`, result screen | Drawn on Canvas, no chart library |
| 22 | Progress over runs for one test | Inferred | Built now (app trend card) | app `PerfHistory.trends` | — |
| 23 | Speed splits (every 20 km/h or 10 mph) | Inferred | Built now (app) | app `PerfMath.speedSplits` | — |
| 24 | Rename a result | Confirmed | Plan | — | Needs a camera field (note in results index); small API addition |
| 25 | Delete a result | Inferred | Have (cam); Built now (app, behind the S9 check) | API §17.6 | — |
| 26 | Garage: vehicle profiles (make, model, year, drivetrain, intake, mods) | Confirmed | Built now (app, kept on the phone) | app `PerfStore`, `GarageScreen` | Name, year, weight, drive, engine, drag area, loss |
| 27 | Power / dyno estimate | Confirmed (third-party app with Dragy hardware); Dragy itself: inferred | Built now (app: wheel and engine power vs speed, grade-corrected) | app `PerfMath.power` | Phone-side because only the phone knows the car's weight |
| 28 | Weather / density altitude / SAE correction | Confirmed (weather API, density-altitude script; SAE in the third-party app) | Plan (maths built and tested: `airDensity`, `densityAltitude`, `saeCorrection`) | app `PerfMath` | Needs a weather source: internet, or manual entry. See *Owner decisions* |
| 29 | Units: speed, distance, power | Confirmed (speed, ft/m, altitude, °C/°F) | Built now (app: km/h or mph, m or ft, kW, hp or PS) | app `PerfSettings` | Temperature only matters once weather exists |
| 30 | Result share card | Confirmed ("Score Sharing", share activities) | Built now (app: 1080×1350 card via the share sheet) | app `ShareCard` | No location on the card |
| 31 | Exports (CSV, VBO) | Inferred (Dragy video/file export confirmed) | Have (cam §17.6); Built now (app share sheet) | API §17.6 | VBO is a file format name only |
| 32 | Lap timing: start/finish line, laps, best/last, live delta | Confirmed (separate lap app) | Have (cam §17.5); Built now (app laps screen) | API §17.5; app `PerfLapsScreen` | — |
| 33 | Reference lap (race a saved lap) | Confirmed (predictive timing in the lap app) | Have (cam); Built now (app: tap a lap in a result) | API §17.5 | — |
| 34 | Saved tracks / lines | Inferred | Built now (app: lines kept on the phone, put back on the camera) | app `SavedLine` | — |
| 35 | Sector times | Confirmed (lap app) | Plan | — | Needs extra lines in perfd (§17.5 has one line) |
| 36 | Video with data overlay | Confirmed (video capture, transcribe, overlay in the lap app) | **Built now (cam, recorderd boots)**: the performance card burned into the front clips (`burnin_performance`); Plan (app README *Overlays*) for a phone-side overlay | recorderd `perfcard`, osd `PerfPainter`; API §10.1, §17.2 | Speed, test, state, timer in hundredths, result and quality, distance splits, laps (clock, delta, last, best); 10 s after a result. cardv boots: none |
| 37 | Result → video clip link | Inferred | Have (cam `clips` ranges); Built now (app opens the clip in the Viewer) | API §17.6 | Opens the clip; seeking to `clip_from_s` is a Viewer follow-up |
| 38 | 3D replay / map replay of a run | Confirmed (lap app) | Plan | — | Trace has lat/lon; a map view like Trips is straightforward |
| 39 | Leaderboards (global, friends, per car) | Confirmed | **Owner** | — | See proposal below. No backend built |
| 40 | Social feed, friends, likes, comments | Confirmed | **Owner** (out of scope by default) | — | Needs accounts; conflicts with "no account" pairing promise |
| 41 | Shop, device firmware, device files | Confirmed | Have in our own terms (OTA, files) | API §8, §11 | Not Performance features |
| 42 | Compare two runs side by side | Inferred | Plan | — | Overlay two traces on the result charts |

## Built in this branch

**Camera (separate commit, `perf, core, camweb: …`):**
- distance tests (`end_distance_m`) with rollout;
- trap speed;
- road grade from GPS altitude (`elevation_change_m`, `slope_pct`, trace `alt_m`);
- the simulated drive gets a 1 % downhill;
- documented in API.md §17 and CONTRACTS.

**App:**
- model and maths (`PerfModel`, `PerfMath`, `PerfCatalog`) with tests;
- the simulated Performance service (`FakePerformance`), following §17.3 closely enough for every screen;
- the events stream reopened with `performance=1` while a Performance screen holds it (one socket per key);
- the core bridge for every §17 call;
- screens: dashboard, tests, history, result, laps and garage, with view-model tests.

## Owner decisions

1. **Leaderboards (proposal, not built).** Dragy-style boards need a server that trusts results.
   The proposal:
   - **Opt-in, per result.** Nothing leaves the phone unless the owner taps *Submit*.
   - **Signed results.** The camera already has a device key (Incident packs). perfd would sign
     `{result summary, trace hash, camera id, firmware}` with it. The server checks the signature
     and the quality grade, rejects poor GPS and downhill beyond 1 %, and bins by test and
     drivetrain or intake.
   - **Pseudonymous.** A per-owner random handle and car nickname, with no location; the trace is
     stored only as a hash unless the owner attaches it.
   - **Infrastructure.** A small service (for example a Worker with a database), a signed
     upload endpoint, read-only board pages and a moderation flag.
   - **Cost and risk.** Hosting, abuse handling, privacy policy, and street-racing optics (boards
     could be limited to results marked "track").
   - **Decision needed:** whether to do this at all, the hosting, and the policy on public-road
     results.
2. **Weather source for density altitude / SAE correction.** Either a weather API (needs the
   phone's internet and a location, which conflicts with "nothing leaves the car"), or manual
   entry of temperature, pressure and humidity. The maths is built; only the input is missing.
3. **Social features (feed, friends).** Default: not planned. They need accounts.

## Sources

- The Dragy Android app (APK assets, strings and class names), inspected locally. The test-mode
  list, custom-range validation messages, the rollout note, slope height difference, valid-score
  setting, garage fields, units, weather and density altitude, score sharing, leaderboard, history,
  rename, video and social features all come from there.
- Dragy·Lap on the App Store: https://apps.apple.com/us/app/dragy-lap/id1617703369 (predictive lap
  timing, video overlay, 3D replay, lap leaderboards).
- PerfExpert on Google Play: https://play.google.com/store/apps/details?id=com.perfexpert (power
  curves, slope correction, SAE/DIN correction with Dragy hardware).
- Official site: https://www.godragy.com/ (1/4 mile and lap time, global leaderboard, comparing
  with friends, on-device storage, 25 Hz GPS, 6-axis IMU).
