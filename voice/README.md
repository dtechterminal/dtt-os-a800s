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

## Making the clips

`tools/voicegen` renders only the clips whose text or voice changed. It runs on a computer, never on the camera.

```sh
cargo run -p voicegen -- render --dry-run        # what would be fetched, and how many characters
SARVAM_API_KEY=… cargo run -p voicegen -- render # Sarvam Bulbul v4 Flash, 1 request every 3 s
cargo run -p voicegen -- check [--lang en]       # offline: every clip present, current and intact
cargo run -p voicegen -- pack [--lang en]        # built-in English + the app's packs (after check of those languages)
cargo run -p voicegen -- decode clips/hi/rear_lost.wav /tmp/rear_lost.wav   # plain PCM to listen to
```

- **Voices.** The Sarvam voices are the defaults, `simran_en_customer` and `ritu_hi_customer`. The key is (`SARVAM_API_KEY` in its worker secrets). It is read from the environment only, never written to disk, and never printed. Sarvam's raw replies are cached in `target/voicegen-cache/`, so a rerun or a change to the clean-up costs nothing.
- **Cost.** The whole catalogue is 2,347 characters across 86 clips in both languages. Bulbul v4 Flash costs ₹20 per 10,000 characters, so a full render costs about ₹5.
- **Other engines.** Any engine works through `render --import DIR --label NAME`. Put `DIR/<lang>/<id>.wav` files there (16-bit PCM, any sample rate, for example Kokoro at 24 kHz). They are resampled to 16 kHz and go through the same clean-up.
- **Clean-up.** Every clip gets:
  - a 120 Hz high-pass, because the speaker is small;
  - silence trimmed to 30 ms before and 80 ms after;
  - 5 ms fades;
  - the peak normalised to -1 dBFS.
- **Rights.** Sarvam's EULA assigns the generated audio to the account that paid for it (the owner's) and allows commercial use on paid credits. Kokoro-82M is Apache-2.0.

## Writing lines
- Short and plain: the driver hears it once, at speed. The tool refuses lines over 120 characters.
- `important` is for anything the driver must know: not recording, the rear camera lost, heat, security. Everything else is `all`.
- Never put a code, a passphrase or a name in a clip. The pairing check code is spoken digit by digit from `digit_0`…`digit_9`.
- Hindi is written the way people speak it. English loanwords stay in English (रिकॉर्डिंग, कार्ड, लाइव व्यू).
