# Releasing DTT Dashcam

One GitHub release carries the camera update and both Android packages (DECISIONS D16). It is
built, signed and published by `.github/workflows/release.yml` when a version tag is pushed;
signing happens in CI with keys from the repository secrets (D22).

## Cutting a release

1. Everything for the release is merged into `api-core` and CI there is green.
2. Pick the version: `X.Y.Z`, each part 0..99, greater than the last release (the workflow
   refuses anything else). 0.0.N is reserved for dry runs; real releases start at 0.1.0.
3. Tag the `api-core` commit with an **annotated** tag. Its message is the release notes. An
   optional line `min-counter: N` sets the camera's anti-rollback floor (default: the release's
   own counter).

   ```sh
   git switch api-core && git pull
   git tag -a v1.2.0 -m "DTT Dashcam 1.2.0

   - What changed, for the owner."
   git push origin v1.2.0
   ```

4. The workflow (about 75 minutes, most of it Buildroot) builds, signs, checks and publishes
   the release with these assets:

   | Asset | What |
   |---|---|
   | `dtt-dashcam-1.2.0.dttpkg` | camera update package (slot image, signed, `dtt-update-manifest-v1`) |
   | `dtt-a800s-full-1.2.0.apk`, `dtt-a800s-live-1.2.0.apk` | `dtt.a800s` and `dtt.a800s.live`, signed with dtt-release and the rotation lineage |
   | `FW_DR2800.bin` | the ready file for the memory card: the signed SD set on 70mai's stock 2.2.31ww ("The ready card file") |
   | `release.json` | the index the app reads ("How the app finds releases") |
   | `dtt-install-windows.zip`, `dtt-install-macos.zip`, `dtt-install-linux-x86_64.tar.gz`, `dtt-install-linux-aarch64.tar.gz` | the installer (tools/install) with the signed SD set beside it, for people who build the card file from their own 70mai file; no version in the names, so `releases/latest/download/…` links keep working |
   | `dtt-dashcam-1.2.0-sdcard-set.zip` | that signed SD set alone (`dtt-sdcard-set-v1`, folder `a800s-1.2.0`), for the web installer ("Opening the web installer") |
   | `dtt-dashcam-1.2.0-slot.img` | the slot image inside the package (for `arm`, inspection) |
   | `dtt-dashcam-1.2.0-sources.tar` | corresponding source of the GPL/LGPL packages in the slot image, licence texts, Buildroot and its configuration, our Buildroot tree, `SOURCES.md` (how to rebuild); about 250 MB. os/README.md "GPL and other copyleft in the image" |
   | `dtt-dashcam-1.2.0-sizes.txt`, `dtt-dashcam-1.2.0-legal-manifest.csv` | image sizes; the Buildroot licence manifest |
   | `SHA256SUMS` | all of the above |

   No release goes out without the source: `tools/release/check-sources.py` checks the tar
   against the image's `legal-manifest.csv` (every GPL/LGPL package's source archive,
   `SOURCES.md` for this version, licences, Buildroot, our defconfig, under GitHub's 2 GiB
   asset limit) in the camera job, the signing job and again before publishing.

A failed run publishes nothing. Fix the cause, delete the tag (`git push origin :v1.2.0`,
`git tag -d v1.2.0`), and tag again; nothing was released, so the version can be reused.

### The ready card file

The `installers` job makes `FW_DR2800.bin` with no input from anyone (D29): it downloads 70mai's stock
2.2.31ww image from `STOCK_URL` (the 350d repository, pinned to a commit), checks the ZIP against
`STOCK_ZIP_SHA256`, and runs the packed Linux `dtt-install` on it. That program checks the set's
signature, takes only an image in `fwpack::sdcard::KNOWN_STOCK`, builds with the one tested boot
set-up, and checks the result. So the file is what `dtt-install` makes on a person's computer, apart
from its PackTime (the build time).

- 1.2.0 was built and published by hand on the owner's Mac (25 Dec 2026), with the programs of 1.1.0's
  installers, whose code had not changed. Its new files have no attestation.
- The stock image is not uploaded, as an artifact or an asset. `FW_DR2800.bin` does hold 70mai's
  kernel, drivers and stock recorder, in dry-run artifacts too.
- If the download fails, the job fails and nothing is published. When it was a passing fault, use *Re-run
  failed jobs*. If the file is gone for good, point `STOCK_URL` at another copy; if its ZIP differs,
  change `STOCK_ZIP_SHA256` too. The image inside must still be a known one.
- Everyone gets the same PackTime, so a camera that already runs this file skips it. To install the
  same release again, add an empty `FORCEUPD.txt` to the card, and delete both files afterwards.

### Dry run

Actions → release → Run workflow, on `api-core` only (the workflow refuses any other ref, since
a dry run signs with the real keys), version `0.0.N`. It runs every job with the
real keys (so it also checks the secrets) and uploads everything as the artifact
`release-dry-run` instead of publishing (kept 14 days; the signed intermediates 7), the
sources tar included. Its counter
(N) is below every real release, so a dry-run package can be installed on a lab camera and never
blocks a real release. The dry run's SD set and installers are signed the same way; an SD install
has no counter check on any version. Once the repository is public, workflow artifacts can be downloaded by
anyone signed in to GitHub, so a dry-run package is installable on any camera still below
counter N (a freshly armed lab camera has counter 0).

### The `release` environment

The builds (`camera`: Buildroot in Docker; `android`: Gradle) run without any secret and hand
their output on as workflow artifacts (`camera-build`, `android-build`). So do the installer programs
(`installer-programs`, on Windows, macOS and Linux runners) and the job that packs them with the
signed set (`installers`). The programs are not signed for Windows or by an Apple Developer ID;
README "Install" tells people what their system will say. Only the two signing
jobs (`sign-camera`, `sign-android`) run in the GitHub environment `release`; they build
`dtt-release` or install build-tools, sign, check, attest and upload the signed sets (`camera`,
`android`) that the `release` job publishes. In the
repository settings, give it: deployment branches and tags limited to `api-core` and tags `v*`,
the owner as required reviewer, and the four signing secrets (`DTT_RELEASE_KEY`,
`ANDROID_RELEASE_KEYSTORE_B64`, `ANDROID_RELEASE_KEYSTORE_PASS`, `ANDROID_SIGNING_LINEAGE_B64`)
as environment secrets instead of repository secrets. Until that is done the jobs still read the
repository secrets.

```sh
gh workflow run release.yml --ref api-core -f version=0.0.1
gh run watch "$(gh run list --workflow release.yml --limit 1 --json databaseId --jq '.[0].databaseId')"
gh run download <run-id> -n release-dry-run -D /tmp/dtt-dry-run
```

## Versions and the counter

`tools/release/version.sh` turns the tag into the identity every part uses:

| | Value for v1.2.0 |
|---|---|
| version (camera `release.json`, manifest, APK versionName) | `1.2.0` |
| camera counter (anti-rollback, updater/README.md) | `10200` = X·10000 + Y·100 + Z |
| APK versionCode | `10200` (same number) |
| `min_counter` | `10200`, or the tag's `min-counter: N` |

The counter grows with the version and needs no state in the repository. The workflow refuses a
tag whose counter is not above every published release. A camera accepts a package only when
its counter is above the installed one, and after confirming a slot raises its floor to
`min_counter`, so it never goes back below it.

## How the app finds releases

The app asks GitHub for the latest release of `dtechterminal/dtt-os-a800s`
(`GET https://api.github.com/repos/dtechterminal/dtt-os-a800s/releases/latest`), downloads its
`release.json` asset and reads it:

```json
{"format":1,"tag":"v1.2.0","version":"1.2.0","published_at":"2026-12-20T12:00:00Z",
 "app":[{"flavor":"full","package":"dtt.a800s","version_code":10200,"version_name":"1.2.0","asset":"dtt-a800s-full-1.2.0.apk","sha256":"<64 hex>","size":123,"cert_sha256":"<64 hex>"},
        {"flavor":"live","package":"dtt.a800s.live","version_code":10200,"version_name":"1.2.0","asset":"dtt-a800s-live-1.2.0.apk","sha256":"<64 hex>","size":123,"cert_sha256":"<64 hex>"}],
 "camera":{"version":"1.2.0","counter":10200,"min_counter":10200,"asset":"dtt-dashcam-1.2.0.dttpkg","sha256":"<64 hex>","size":123,"release_key_id":"b5b793aaa3814bcc","scope":"reboot"},
 "addons":[{"name":"navd","version":"1.2.0","counter":10200,"asset":"dtt-navigation-1.2.0.dttpkg","sha256":"<64 hex>","size":123,"release_key_id":"b5b793aaa3814bcc"}]}
```

- One line, fields in this order, `format` 1 (a reader refuses other formats). `published_at` is
  the time the workflow wrote the file, seconds before GitHub's own `published_at`.
- `app`: always `full` then `live`, same versionCode and signer. `cert_sha256` is the SHA-256 of
  the dtt-release signing certificate, so the app can check it against its own signer before
  offering an update (Android refuses a mismatched update anyway).
- `camera`: copied from the package's signed manifest after the camera's own checks
  (`dtt-release release-index`); `sha256` is the package's, which is the upload id in
  `PUT /api/v1/update/package/{sha256}` (API.md §11). `scope` is `reboot` for slot packages.
  The app offers the update when `counter` is above the camera's `current.counter`.
- `addons` (since the release after 1.0.0, whose app ignores it): programs that are not in the
  firmware, today navigation (navd/README.md), signed with the same key for exactly this release.
  The app looks for them in the release its camera runs, `releases/tags/vX.Y.Z`, not in the
  latest one.
- Each asset's download URL is in the GitHub release's `assets[]` by name; the app checks
  `size` and `sha256` before using a file.

The repository is public, so the unauthenticated API answers, and the workflow attests build
provenance (it skips attestations on a private repository).

`tools/release/check-release-json.py release.json DIR` checks a file and its assets against this
format; the workflow runs it before publishing.

## Opening the web installer

The page `/dashcam/install/` on the owner's site (webflash, `SITE.md` "Dash cam") builds the same
image as `dtt-install`, in the browser. It is closed today: it pins no release key, no set is on the
server, and Cloudflare Access covers `/dashcam`. To open it, with a release `vX.Y.Z` made by this
workflow (1.0.0 has no set):

1. **Get and check the set**, on a checkout of the tag:

   ```sh
   V=X.Y.Z; PK=$(sed 's/#.*//' updater/keys/release-pubkeys.txt | xargs)
   gh release download "v$V" -p "dtt-dashcam-$V-sdcard-set.zip" -D /tmp/dashcam-set
   gh attestation verify "/tmp/dashcam-set/dtt-dashcam-$V-sdcard-set.zip" --repo dtechterminal/dtt-os-a800s
   unzip "/tmp/dashcam-set/dtt-dashcam-$V-sdcard-set.zip" -d /tmp/dashcam-set
   cargo run --release -p dtt-release -- sdset-verify --dir "/tmp/dashcam-set/a800s-$V" --public-key "$PK"
   ```

   It must say `boot-env stock mma-heap 0x10000000`.
2. **Build the packer with the key pinned**, on the same checkout, and check that `fwpack.json` says
   `"build": "release"`, a commit without `-dirty` and key id `b5b793aaa3814bcc`:

   ```sh
   DTT_RELEASE_PUBKEYS="$PK" tools/fwpack/web/build.sh /tmp/dashcam-bundle
   ```

   A packer built before `dtt-install` existed made the untested A/B set-up. It refuses these sets
   ("unknown field `install`"), so an old bundle on the site fails closed; replace it.
3. **Put the set on the server** (R2, bucket `dtt-images`): the slot image and the pictures first, then
   the manifest and its signature, `latest.json` last. Never overwrite a published set.

   ```sh
   cd "/tmp/dashcam-set/a800s-$V"; B="dtt-images/dashcam/a800s-$V"
   for f in slot.img *.jpg; do
     case $f in *.jpg) t=image/jpeg ;; *) t=application/octet-stream ;; esac
     wrangler r2 object put "$B/$f" --file "$f" --content-type "$t" --remote
   done
   wrangler r2 object put "$B/manifest.json" --file manifest.json --content-type application/json --remote
   wrangler r2 object put "$B/manifest.sig" --file manifest.sig --content-type application/octet-stream --remote
   echo "{\"set\": \"a800s-$V\"}" > ../latest.json
   wrangler r2 object put dtt-images/dashcam/latest.json --file ../latest.json --content-type application/json --remote
   ```
4. **Build and deploy the site** with the bundle (copy `/tmp/dashcam-bundle` to the site's machine):
   `webflash/tools/build-site.sh DIST --agent AGENT --dashcam BUNDLE`, then `webflash/deploy/README.md`
   "To deploy". The site's page tests take a bundle built with `--fixture`.
5. **Try it before it is public**, signed in through Access: build with your own 70mai file, take the
   *Download* link, and run `dtt-fwpack check FW_DR2800.bin`. It must say `70mai's bootcmd, not armed`
   and `media heap 0x10000000`. The page hands out the app only when the set names one; ours doesn't,
   the app is on GitHub.
6. **Open it:** in Cloudflare Access, take `/dashcam` (with `/dashcam/images`) out of the
   application's paths, and check in a private window that `/dashcam/install/` opens and `/flash` still
   asks for a sign-in.

For each later release only steps 1 and 3 are needed, and step 2 and 4 when `tools/fwpack` or the
release key changed.

## Signing

### Camera packages

Ed25519 key, public half in `updater/keys/release-pubkeys.txt` (key_id `b5b793aaa3814bcc`),
built into every updater. The seed is the secret `DTT_RELEASE_KEY`, exactly the file
`dtt-release keygen` writes (64 hex and a newline). The owner keeps the offline backup in
`~/a800s-dtt-build/release-keys/`; it is never in the repository. `tools/release/package-camera.sh`
signs, refuses a key that is not in the committed list, and verifies the package. See
updater/README.md "Release and signing", including signing offline instead.

### Android signing

The owner's installed apps are signed with the Android debug certificate
(`df79e1a7…831931`). Release APKs are signed with the dtt-release key (PKCS12, EC P-256, secret
`ANDROID_RELEASE_KEYSTORE_B64`, password `ANDROID_RELEASE_KEYSTORE_PASS`) and carry the
apksigner rotation lineage debug → dtt-release (`ANDROID_SIGNING_LINEAGE_B64`), so Android
accepts them as updates of the debug-signed installs. `tools/release/sign-apk.sh` signs with
APK Signature Scheme v3 only (minSdk 29, so v3 covers every supported device and the old key is
not needed), `--rotation-min-sdk-version 28`, then checks that v3 verifies, that the lineage in
the APK runs from the debug certificate to the signer, and the package name and versions.
`tools/release/android-signing.conf` holds both certificate digests; pin
`RELEASE_CERT_SHA256` there after the first dry run (the `cert_sha256=` in its log or
`release.json`), and every later signer must match it.

## Rotating keys

**Camera release key** (planned, or after a leak):

1. `dtt-release keygen --out new.key` offline; keep a backup next to the old one.
2. Add the new public key to `updater/keys/release-pubkeys.txt` (both keys listed) and release
   normally, still signed with the old key (`DTT_RELEASE_KEY` unchanged). Cameras that install it
   trust both keys.
3. Replace the secret: `gh secret set DTT_RELEASE_KEY < new.key`. Remove the old public key from
   the file and release again, now signed with the new key. Cameras that skipped step 2 must
   install that release first (the app can only push packages a camera trusts).
4. After a leak, raise the floor in step 3 (`min-counter:` equal to its counter) so nothing
   signed with the old key before can come back.

**Android key.** Make a new PKCS12 key, extend the lineage (`apksigner rotate --in lineage
--out lineage2 --old-signer --ks old.p12 --new-signer --ks new.p12`), replace the three
Android secrets, update `RELEASE_CERT_SHA256`, and release. The lineage must keep the debug
certificate as its first entry while any debug-signed install is still in use.

## Testing the pipeline

```sh
tools/release/test.sh            # version scheme, slot checks, package-camera.sh, release.json,
                                 # legal-sources.py and check-sources.py (synthetic legal-info),
                                 # package-sdset.sh, dtt-install on a synthetic 70mai file,
                                 # package-installers.py
APK=app/phone/build/outputs/apk/live/release/phone-live-release-unsigned.apk \
  BUILD_TOOLS=$ANDROID_HOME/build-tools/37.0.0 tools/release/test.sh   # + sign-apk.sh
cargo test -p dtt-release        # CLI round trip and the release.json shape
```

All of them use throwaway keys made in a temp directory. CI runs `tools/release/test.sh` in the
rust workflow and at the start of every release.
