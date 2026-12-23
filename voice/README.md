# Voice prompts (UI-13)

What the camera says through its own speaker, in English and Hindi. The phone and the car are never used, so music and media controls are left alone.

English is built into the camera's firmware. Any other voice is a *voice pack* the app carries and installs on the camera (API §10.6); by default the app keeps the camera in the app's language, and *Settings → Camera voice* lets the owner pick one by hand or go back to the built-in English.

- `catalog.toml`: every clip id, its group and level, and its text in each language, plus the voice settings.
- `clips/<lang>/<id>.wav`: the rendered clips, 16 kHz mono IMA ADPCM (about 8 KB a second). ffmpeg and every WAV player read them.
- `clips/manifest.json`: sha256, length and source of every clip, and a key over voice and text so a changed line shows up as stale.
- `packs/en.dttvoice`: the built-in English pack (see "Built-in voice" below), for the firmware image: `dtt-fwpack vendor --voice` puts it in the vendor image at `/customer/.dtt/voice/en.dttvoice` (tools/fwpack/README.md). A pack may be at most 1.5 MiB. Other languages go to `app/phone/src/full/assets/voice/<lang>.dttvoice`, which the app installs on the camera. Format: `dtt_core::voicepack` (`DTTVOX01`, a JSON header, then the clips).

The camera-side player, the settings and the "say" request are in [docs/CONTRACTS.md](../docs/CONTRACTS.md#voice-prompts-ui-13). The player is recorderd's job from Phase 2. Until then the stock recorder owns the speaker.

## Built-in voice

For now the built-in English voice is **Kokoro-82M, voice `af_heart`** (American English, female), at speed 1.0, labelled `English · Kokoro Heart`, source `import:kokoro-82m:af_heart:speed1`. The design (UI-13) is Sarvam's Simran, but the Sarvam account has no credits, so the owner chose Kokoro for the interim (19 Dec 2026). When credits are topped up, set `engine.voices.en.label` in `catalog.toml` back to `English · Simran` and run `render --lang en`: the Sarvam source key differs, so every English clip is fetched again. Hindi (Ritu) is not rendered yet, so for now run `check` and `pack` with `--lang en`.

Kokoro runs on the computer, outside the repo: a Python 3.12 venv with `kokoro` 0.9.4 and `misaki[en]` 0.9.4 (which needs Python below 3.13), the spaCy model `en_core_web_sm` 3.8.0, and the weights from `hexgrad/Kokoro-82M` on Hugging Face. misaki bundles espeak-ng (`espeakng-loader`), so Homebrew's is not needed. With torch 2.16, uninstall `spacy-curated-transformers`, `curated-transformers` and `curated-tokenizers`: they use the removed `torch.jit.script` and break spaCy's import, and only the `trf` model needs them. Render each line's `en` text exactly, as 24 kHz 16-bit WAVs in `DIR/en/<id>.wav` (`KPipeline(lang_code="a")`, `voice="af_heart"`, `speed=1.0`), then:

```sh
cargo run -p voicegen -- render --import DIR --label kokoro-82m:af_heart:speed1 --lang en
cargo run -p voicegen -- check --lang en
cargo run -p voicegen -- pack --lang en
```

## Speed-camera alerts

A separate clip set for speedcamd (speedcam/README.md): `speedcam/catalog.toml` (45 clips, ids =
`dtt_core::speedcams::VOICE_CLIPS`), clips in `speedcam/clips/`, the packs
`packs/speedcam-en.dttvoice` and `packs/speedcam-hi.dttvoice`. They are never in the firmware: the
app carries both and pushes the one the owner picks (*Settings › Speed cameras › Alert voice*) with
`PUT /api/v1/speedcams/voice` (API.md §18.2). Every voicegen command takes `--set speedcam`:

```sh
cargo run -p voicegen -- render --set speedcam --import DIR --label kokoro-82m:af_heart:speed1 --lang en
cargo run -p voicegen -- render --set speedcam --import DIR --label kokoro-82m:hf_alpha:speed1.1 --lang hi
cargo run -p voicegen -- render --set speedcam --import DIR2 --label kokoro-82m:hf_alpha:speed1.25 --lang hi --only sc_at_10
cargo run -p voicegen -- check --set speedcam
cargo run -p voicegen -- pack --set speedcam
```

- **English**: Kokoro-82M `af_heart` as above, `English · Kokoro Heart`.
- **Hindi** (owner, 20 Dec 2026): Kokoro-82M `hf_alpha` (female) at speed 1.1, and "दस मीटर।"
  at 1.25 so it stays under a second (0.92 s; at 60 km/h the last 10 m take 0.6 s), labelled
  `हिन्दी · Kokoro Alpha` (`KPipeline(lang_code="h")`). Kokoro's Hindi goes through misaki's
  espeak-ng G2P, already in the venv, so nothing more is installed; the voices come from the same
  Hugging Face repo (`voices/hf_alpha.pt`). Chosen without listening, by speech recognition
  (Whisper large-v3-turbo, Hindi, offline) of every clip in all four Hindi voices (`hf_alpha`,
  `hf_beta`, `hm_omega`, `hm_psi`): at speed 1.0 `hf_alpha` and `hm_omega` were best (character
  error 0.10, loanwords and digits normalised), `hf_beta` misheard limits (25 as 20, 105 as 120)
  and `hm_psi` dropped "साठ"; at 1.1 `hf_alpha` scored 0.083 and `hm_omega` 0.115 (95 heard as
  90). Joined as speedcamd joins them, the pack's sentences come back as "साधे 400 मीटर आगे,
  स्पीर कैमरा, स्पीर लिमिट साथ" and "एक किलो मीटर आगे, एवरेज स्पीड कैमरा, स्पीड लिमिट सौ"
  (Whisper drops some aspiration). A person has not listened to it yet. Weak spots shared by every voice: "एक सौ पाँच" is often heard as 150, and espeak says
  ढ़ as r + h ("सारहे").
- **Word order.** English says "Speed camera ahead" "in 450 metres." "Speed limit 60."; Hindi
  puts the distance first: "साढ़े चार सौ मीटर आगे" "स्पीड कैमरा।" "स्पीड लिमिट साठ।". The Hindi
  voice has `order = ["distance", "type", "limit"]` in the catalogue, which `pack` writes into the
  pack's header (`dtt_core::voicepack::Header::order`); speedcamd joins the parts in that order.
  So the Hindi distance lines end in "आगे" and its type lines do not. English packs leave the field
  out and are the same bytes as before. Firmware from before the field refuses the Hindi pack.

Render a language's lines into `DIR/<lang>/<id>.wav` with the Kokoro venv above (outside the
repo): `VENV/bin/python tools/voicegen/kokoro_render.py voice/speedcam/catalog.toml DIR VOICE 1.0
LANG` renders each line's text exactly, as 24 kHz 16-bit WAVs, with
`KPipeline(lang_code=VOICE[0])`, and writes `DIR/report-VOICE.json` (length, level, phonemes).

Licences (checked 20 Dec 2026): the Kokoro-82M weights are Apache-2.0 (model card); the `kokoro`
0.9.4 and `misaki` 0.9.4 packages are Apache-2.0 (package metadata). misaki loads espeak-ng
(GPL-3.0) as its fallback phonemiser at render time only: nothing of it is in the clips, the repo
or the camera.

## Driving prompts: clip ids

What speedcamd, and turn-by-turn guidance, can say. All of it is in **one pack per language**, the
*driving pack* (`voicegen --set speedcam`, `voice/packs/speedcam-<lang>.dttvoice`): the app pushes
it with `PUT /api/v1/speedcams/voice`, the camera keeps it as `/data/speedcams/voice.dttvoice`. So
there is one language choice, one upload and one file for the speed cameras, the two warnings and
the guidance. The prompt pack (`catalog.toml`) is another pack and has none of these.

The 45 `sc_*` ids are required (`dtt_core::speedcams::VOICE_CLIPS`), as before. The ids below are
**optional** for the camera (`dtt_core::voicepack::DRIVING_EXTRA_CLIPS`): firmware from before them
takes the pack and ignores them, and a camera with an older pack does not have them, so **ask the
pack before you say one** (`Voice::render` gives `None`) and fall back to a chime or silence.

| Id | English |
|---|---|
| `overspeed` | Watch your speed. |
| `rest_reminder` | You have been driving for a long time. Please take a break. |
| `nav_in_<metres>`: 50, 100, 150, 200, 250, 300, 400, 500, 600, 700, 800, 900, 1000, 1500, 2000, 3000, 5000, 10000 | In three hundred metres, / In one and a half kilometres, |
| `nav_left`, `nav_right` | turn left. |
| `nav_slight_left`, `nav_slight_right` | turn slightly left. |
| `nav_sharp_left`, `nav_sharp_right` | turn sharply left. |
| `nav_keep_left`, `nav_keep_right` | keep left. |
| `nav_exit` | take the exit. |
| `nav_roundabout_1` … `nav_roundabout_8` | at the roundabout, take the first exit. |
| `nav_roundabout` | enter the roundabout. (exit unknown, or above 8) |
| `nav_uturn` | make a U-turn. |
| `nav_continue` | continue straight. |
| `nav_arriving` | you will reach your destination. (after a distance) |
| `nav_arrive` | You have arrived. (on its own) |
| `nav_rerouted` | Route recalculated. (on its own) |
| `nav_then` | then |

**Joining**, the same in every language, so guidance needs no `order`:

```text
[nav_in_<metres>] <manoeuvre> [nav_then [nav_in_<metres>] <manoeuvre>]
"In three hundred metres," "turn left." "then" "at the roundabout, take the second exit."
```

A manoeuvre is any of `nav_left` … `nav_arriving`. Pick the nearest distance that is in the list;
there is no clip for others. The words for numbers, cases and plurals are inside the clips, never
put together from digits.

## Making the clips

`tools/voicegen` renders only the clips whose text or voice changed. It runs on a computer, never on the camera.

```sh
cargo run -p voicegen -- render --dry-run        # what would be fetched, and how many characters
SARVAM_API_KEY=… cargo run -p voicegen -- render # Sarvam Bulbul v4 Flash, 1 request every 3 s
cargo run -p voicegen -- check [--lang en]       # offline: every clip present, current and intact
cargo run -p voicegen -- pack [--lang en]        # built-in English + the app's packs (after check of those languages)
cargo run -p voicegen -- decode clips/hi/rear_lost.wav /tmp/rear_lost.wav   # plain PCM to listen to
```

- **Voices.** Every clip that ships is rendered with **Kokoro-82M** (Apache-2.0): English `af_heart`, Hindi `hf_alpha`, imported with `render --import`. The Sarvam path in `voicegen` is optional: it needs your own `SARVAM_API_KEY` in the environment (never written to disk or printed), and no shipped clip uses it. Raw replies are cached in `target/voicegen-cache/`, so a rerun or a change to the clean-up costs nothing.
- **Cost.** The whole catalogue is 2,347 characters across 86 clips in both languages. Bulbul v4 Flash costs ₹20 per 10,000 characters, so a full render costs about ₹5.
- **Other engines.** Any engine works through `render --import DIR --label NAME`. Put `DIR/<lang>/<id>.wav` files there (16-bit PCM, any sample rate, for example Kokoro at 24 kHz). They are resampled to 16 kHz and go through the same clean-up.
- **Clean-up.** Every clip gets:
  - a 120 Hz high-pass, because the speaker is small;
  - silence trimmed to 30 ms before and 80 ms after;
  - 5 ms fades;
  - the peak normalised to -1 dBFS.
- **Rights.** Every shipped clip is Kokoro-82M output (Apache-2.0); `voice/clips/manifest.json` and `voice/speedcam/clips/manifest.json` record each clip's source. If you render with Sarvam yourself, its EULA assigns the audio to the account that paid for it.

## Writing lines
- Short and plain: the driver hears it once, at speed. The tool refuses lines over 120 characters.
- `important` is for anything the driver must know: not recording, the rear camera lost, heat, security. Everything else is `all`.
- Never put a code, a passphrase or a name in a clip. The pairing check code is spoken digit by digit from `digit_0`…`digit_9`.
- Hindi is written the way people speak it. English loanwords stay in English (रिकॉर्डिंग, कार्ड, लाइव व्यू).
