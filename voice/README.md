# Voice prompts (UI-13)

What the camera says through its own speaker, in English, Hindi, Spanish, Brazilian Portuguese, Russian, Turkish, Polish and Persian. The phone and the car are never used, so music and media controls are left alone.

English is built into the camera's firmware. Any other voice is a *voice pack* the app carries and installs on the camera (API §10.6), so the camera holds only the language in use; by default the app keeps the camera in the app's language, and *Settings → Camera voice* lets the owner pick one by hand or go back to the built-in English.

- `catalog.toml`: every clip id, its group and level, and its text in each language, plus the voice settings.
- `clips/<lang>/<id>.wav`: the rendered clips, 16 kHz mono IMA ADPCM (about 8 KB a second). ffmpeg and every WAV player read them.
- `clips/manifest.json`: sha256, length and source of every clip, and a key over voice and text so a changed line shows up as stale.
- `packs/en.dttvoice`: the built-in English pack (see "Built-in voice" below), for the firmware image: `dtt-fwpack vendor --voice` puts it in the vendor image at `/customer/.dtt/voice/en.dttvoice` (tools/fwpack/README.md). A pack may be at most 1.5 MiB. Other languages go to `app/phone/src/full/assets/voice/<lang>.dttvoice`, which the app installs on the camera. Format: `dtt_core::voicepack` (`DTTVOX01`, a JSON header, then the clips).

The camera-side player, the settings and the "say" request are in [docs/CONTRACTS.md](../docs/CONTRACTS.md#voice-prompts-ui-13). The player is recorderd's job from Phase 2. Until then the stock recorder owns the speaker.

## Built-in voice

For now the built-in English voice is **Kokoro-82M, voice `af_heart`** (American English, female), at speed 1.0, labelled `English · Kokoro Heart`, source `import:kokoro-82m:af_heart:speed1`. The design (UI-13) is Sarvam's Simran, but the Sarvam account has no credits, so the owner chose Kokoro for the interim (19 Dec 2026). When credits are topped up, set `engine.voices.en.label` in `catalog.toml` back to `English · Simran` and run `render --lang en`: the Sarvam source key differs, so every English clip is fetched again. The English clips must not change by accident: the built-in pack is in the firmware image.

Kokoro runs on the computer, outside the repo: a Python 3.12 venv with `kokoro` 0.9.4 and `misaki[en]` 0.9.4 (which needs Python below 3.13), the spaCy model `en_core_web_sm` 3.8.0, and the weights from `hexgrad/Kokoro-82M` on Hugging Face. misaki bundles espeak-ng (`espeakng-loader`), so Homebrew's is not needed. With torch 2.16, uninstall `spacy-curated-transformers`, `curated-transformers` and `curated-tokenizers`: they use the removed `torch.jit.script` and break spaCy's import, and only the `trf` model needs them. Render each line's `en` text exactly, as 24 kHz 16-bit WAVs in `DIR/en/<id>.wav` (`KPipeline(lang_code="a")`, `voice="af_heart"`, `speed=1.0`), then:

```sh
cargo run -p voicegen -- render --import DIR --label kokoro-82m:af_heart:speed1 --lang en
cargo run -p voicegen -- check --lang en
cargo run -p voicegen -- pack --lang en
```

## Voices and licences

Rule: a language gets a voice only when the licence of the model **and** of every recording behind it lets anybody
ship the rendered clips, also commercially. All voices are computer voices. Checked at the sources on 24 Dec 2026;
the app shows the credits under *Settings › Licences › Camera voices*.

| Language | Voice, version | Licence of the model | Licence of the recordings behind it |
|---|---|---|---|
| English, Hindi, Spanish, Portuguese | [Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M) rev `f3ff3571`: `af_heart`, `hf_alpha` (speed 1.1), `ef_dora`, `pf_dora` | Apache-2.0 | "trained exclusively on permissive/non-copyrighted audio data" (model card) |
| Russian | [Piper](https://huggingface.co/rhasspy/piper-voices) `ru_RU-natasha-medium`, rev `97f21836` | none of its own: the data's licence counts | [SOVA Dataset](https://github.com/sovaai/sova-dataset), Virtual Assistant, LLC, CC BY 4.0; base voice `hifi_tts_92`: [Hi-Fi TTS](https://www.openslr.org/109/), CC BY 4.0 |
| Turkish | [Piper `tr_TR-antalia-medium`](https://huggingface.co/ozgurguler/piper-tr-antalia-medium), rev `22b2a016` | CC BY 4.0 | [Antalia corpus](https://huggingface.co/datasets/cloud0day3/antalia-voice-corpus), Patientdesk.ai, CC BY 4.0, with the speaker's signed consent to redistribution; base voice: LJ Speech, public domain |
| Polish | Piper `pl_PL-mc_speech-medium`, same rev | none of its own | [The MC Speech Dataset](https://www.kaggle.com/datasets/czyzi0/the-mc-speech-dataset), CC0; base voice `rdh`, CC0 |
| Persian | [Ava-82M](https://huggingface.co/xmanii/Ava-82M) 0.2.0, rev `24160e40` | Apache-2.0 | Kokoro-82M as above, and Mana-TTS, CC0, released by the magazine that owns it |

The Russian and Polish voices are on Piper's own list of voices whose whole training chain allows commercial use
(`COMMERCIAL_USE.md` in the voices repository); many of them were retrained in late 2026, so an older download with
the same name does not count. The Antalia corpus asks that nobody passes the voice off as the real person.

**Left out**, for the licence:
- Piper: `tr_TR-dfki` and `ru_RU-ruslan` (CC BY-NC-SA), `ru_RU-irina` (no known licence), `fa_IR-amir` (rights in
  the podcast recordings unclear), `fa_IR-ganji`, `ganji_adabi` and Mana-Persian-Piper (built on it or on lessac),
  `fa_IR-gyro` and `reza_ibrahim` (dataset not to be found, or not on the list).
- Chatterbox, MOSS-TTS, VoxCPM2 and Canora: open weights, but nobody says what they were trained on. EMA Lightning
  and Antalia-2 Mini learned from VoxCPM2's output, so the same goes for them.
- Supertonic (OpenRAIL, use restrictions) and VITS-OpenBible-Turkish (CC BY-SA, which would reach the clips).

**Tools.** `piper-tts` 1.9.2 (GPL-3.0; onnxruntime 1.32.0, onnx 1.23.0, soundfile 0.13.1, numpy 2.5.5),
`ava-tts` 0.2.0 (with Kokoro fork `semidark@b96fef95`, torch 2.6.0, transformers 4.51.3, and the Homo-GE2PE
phonemiser, MIT) and espeak-ng (GPL-3.0) run on the computer, each in its own Python virtual environment outside the
repo. Nothing of them is in the clips, the app or the camera. The renderers are beside `tools/voicegen`:
`kokoro_render.py`, `piper_render.py`, `ava_render.py`, and `kokoro_words.py` for single words.

```sh
VENV/bin/python tools/voicegen/piper_render.py voice/catalog.toml DIR ru_RU-natasha-medium.onnx ru 1.0 0.5 0.333
VENV/bin/python tools/voicegen/piper_render.py voice/catalog.toml DIR tr_TR-antalia-medium.onnx tr 1.0 0.3 0.2 "Lütfen dikkat edin" "sağa dönün"
VENV/bin/python tools/voicegen/ava_render.py voice/catalog.toml DIR 1.05
cargo run -p voicegen -- render --import DIR --label piper:ru_RU-natasha-medium --lang ru
```

**Turkish** is said inside a longer sentence and cut out, because Antalia mumbles short lines on their own. Clips
Whisper misheard were rendered again with other settings and the best take kept; for Hindi, Spanish, Portuguese,
Russian, Polish and Persian their source ends in `:take2`. `kokoro_words.py` says single words inside a longer text and
cuts them out, which helped the digits. **Persian** does not write short vowels, and Ava's phonemiser guessed some
wrong (it read نُه, nine, as "grandchild"): `ava_render.py` has the list of corrections. The Turkish line for a
roundabout with an unknown exit is "dönel kavşakta ilerleyin" because "kavşağa girin" was heard as "karşıya girin",
go to the other side.

### Checked by speech recognition; nobody has listened yet

Every clip was transcribed offline with Whisper large-v3-turbo (`tools/voicegen/check_speech.py`, faster-whisper
1.2.1) and compared with its text, alone and joined into the sentences the camera says (53 for each language: check codes,
parking summaries, camera warnings, guidance). The character error rate counts spelling too, so it is
never quite zero; digits written as figures count as the word.

| | Alone: exact of 132, error rate | Joined: error rate over 53 sequences | Weak spots |
|---|---|---|---|
| English | 128, 0.003 | 0.003 | |
| Spanish | 114, 0.014 | 0.003 | |
| Portuguese | 123, 0.009 | 0.008 | "um" on its own |
| Russian | 131, 0.002 | 0.005 | |
| Polish | 105, 0.033 (the misses are mostly "20" for "dwudziestu") | 0.006 | |
| Turkish | 113, 0.024 | 0.014 | "hafif sağa dönün" is said run together |
| Persian | 74, 0.049 (mostly letters that sound alike) | 0.030 | single digits, above all three and seven to nine |
| Hindi | 39, 0.20 (mostly English words and nukta spelled another way) | 0.129 | single digits (पाँच, छह, नौ) |

(The numbers alone are from before the last few clips were replaced by better takes; the joined ones are of the
shipped clips, except that Portuguese distances and camera names were later taken at speed 1.15, each heard exactly.)
Speech recognition cannot judge accent, stress or how pleasant a voice is, and it is unsure of single words: a
native speaker should listen before a language is advertised.

**Sizes** (bytes). The camera keeps one pack of each kind in `/data`, and a second copy only while a new one is
installed; the app carries them all.

| | Prompts (43 clips) | Driving pack (89 clips) |
|---|---|---|
| English | 578,380 (in the firmware) | 1,083,345 |
| Hindi | 731,536 | 1,196,596 |
| Spanish | 744,827 | 1,098,194 |
| Portuguese | 708,221 | 1,147,685 |
| Russian | 661,889 | 990,246 |
| Turkish | 597,839 | 933,337 |
| Polish | 629,366 | 935,391 |
| Persian | 828,266 | 1,385,530 |

In the app: 13,672,268 bytes in 15 packs. The limit for one pack is 1,572,864.

## Speed-camera alerts

A separate clip set for speedcamd (speedcam/README.md): `speedcam/catalog.toml` (89 clips: the 45 of
`dtt_core::speedcams::VOICE_CLIPS` and the 44 driving prompts below), clips in `speedcam/clips/`, one
pack per language, `packs/speedcam-<lang>.dttvoice`. They are never in the firmware: the
app carries all of them and pushes the one for its own language, or the one the owner picks
(*Settings › Speed cameras › Alert voice*), with
`PUT /api/v1/speedcams/voice` (API.md §18.2). Every voicegen command takes `--set speedcam`:

`sc_over_limit`, `sc_rest` and the guidance clips are `optional = true` in the catalogue: a pack
without them still works (speedcamd chimes for the first two), and `render`, `check` and `pack` skip
them where a language has no text or clip. The packs here have all of them.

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
  out, and so do Spanish and Portuguese. Russian, Turkish, Polish and Persian have the Hindi order:
  "Через четыреста пятьдесят метров" "камера скорости." "Ограничение шестьдесят.". Firmware from
  before the field (before 20 Dec 2026) refuses a pack that has it, says why, and keeps the pack it had.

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

The 45 `sc_*` ids for the cameras are required (`dtt_core::speedcams::VOICE_CLIPS`), as before. The ids below are
**optional** for the camera (`dtt_core::voicepack::GUIDANCE_CLIPS` for `nav_*`, `dtt_core::speedcams::OPTIONAL_VOICE_CLIPS`
for the two warnings): firmware from before them
takes the pack and ignores them, and a camera with an older pack does not have them, so **ask the
pack before you say one** (`Voice::render` gives `None`) and fall back to a chime or silence.

| Id | English |
|---|---|
| `sc_over_limit` | Watch your speed. |
| `sc_rest` | You have been driving for a long time. Please take a break. |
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

- **Voices.** Every clip that ships was rendered on a computer and imported with `render --import`; "Voices and licences" says with what. The Sarvam path in `voicegen` is optional: it needs your own `SARVAM_API_KEY` in the environment (never written to disk or printed), and no shipped clip uses it. Raw replies are cached in `target/voicegen-cache/`, so a rerun or a change to the clean-up costs nothing.
- **Cost** (of the Sarvam path only). The prompt catalogue's English and Hindi are 2,347 characters across 86 clips. Bulbul v4 Flash costs ₹20 per 10,000 characters, so that costs about ₹5.
- **Other engines.** Any engine works through `render --import DIR --label NAME`. Put `DIR/<lang>/<id>.wav` files there (16-bit PCM, any sample rate, for example Kokoro at 24 kHz). They are resampled to 16 kHz and go through the same clean-up.
- **Clean-up.** Every clip gets:
  - a 120 Hz high-pass, because the speaker is small;
  - silence trimmed to 30 ms before and 80 ms after;
  - 5 ms fades;
  - the peak normalised to -1 dBFS.
- **Rights.** No shipped clip comes from a model or data that forbids commercial use ("Voices and licences"); `voice/clips/manifest.json` and `voice/speedcam/clips/manifest.json` record each clip's source. If you render with Sarvam yourself, its EULA assigns the audio to the account that paid for it.

## Writing lines
- Short and plain: the driver hears it once, at speed. The tool refuses lines over 120 characters.
- `important` is for anything the driver must know: not recording, the rear camera lost, heat, security. Everything else is `all`.
- Never put a code, a passphrase or a name in a clip. The pairing check code is spoken digit by digit from `digit_0`…`digit_9`.
- Hindi is written the way people speak it. English loanwords stay in English (रिकॉर्डिंग, कार्ड, लाइव व्यू).
