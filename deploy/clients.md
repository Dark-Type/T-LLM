# adlamrub clients

Use the same server origin and owner token in every client. The backend owns sessions, run status, and history. A run keeps executing when a client disconnects. Reopen the same session by its UUID in any channel.

## Start the CLI

Build the channel binaries from the project root.

```sh
cargo build --locked -p adlamrub-channels
export ADLAMRUB_URL=http://127.0.0.1:8080
export ADLAMRUB_API_TOKEN=your-owner-token
./target/debug/adlamrub sessions
```

Use a trusted HTTPS origin for a hosted backend. For a local Docker backend, add `compose.clients-local.yaml` to the Compose files used for [local deployment](README.md#start-locally). It binds the agent API to loopback. On Windows, the executables in `target/debug` have an `.exe` suffix.

Use `./target/debug/adlamrub` in place of `adlamrub` below when running directly from the build directory. Create a conversation with `adlamrub new "Project notes"`. The CLI accepts `--json` for machine output. It prints the idempotency key before a mutation. If an interrupted submission has an uncertain outcome, repeat the same command with `--key` and that key.

```sh
adlamrub history SESSION_ID
adlamrub send SESSION_ID "Continue the previous task."
adlamrub send --tool-access workspace-read SESSION_ID "List the workspace."
adlamrub watch RUN_ID
adlamrub cancel RUN_ID
```

### Review an action

Ask for the task in your own words. When a tool needs approval, the app opens a review card as soon as the model proposes the action.

For file edits, shell commands, and reminders, inspect the proposal and explicitly choose whether to allow it. `adlamrub watch` shows proposals as they arrive. You can also list them in a second terminal or review them in the GUI conversation.

```sh
adlamrub approvals RUN_ID
adlamrub approve RUN_ID APPROVAL_ID
adlamrub deny RUN_ID APPROVAL_ID
```

For a shell approval marked destructive, review the exact command and use `adlamrub approve RUN_ID APPROVAL_ID --confirm-destructive`. The GUI shows a separate acknowledgement on the approval card.

A Telegram reminder request can be reviewed in the CLI or GUI using the run ID returned by the bot. Each proposal expires after two minutes or when the run stops. [Approval contract](../contracts/runtime-v1.md#action-approvals)

## Enable Telegram

Create a private bot via BotFather and configure its token as `ADLAMRUB_TELEGRAM_BOT_TOKEN`. Set `ADLAMRUB_TELEGRAM_OWNER_ID` to your numeric Telegram user ID. The bot accepts text from that user in the owner's private chat. The Compose override saves the Telegram update offset, session selection, and pending watches in its own volume. [Telegram bot setup](https://core.telegram.org/bots/features#botfather), [Telegram Bot API](https://core.telegram.org/bots/api)

```sh
docker compose -f compose.yaml -f compose.telegram.yaml up -d --build --wait telegram
```

Start the [base stack](README.md#start-locally) first so it has an inference key. To run the bot outside Docker, set the same four variables and launch `target/debug/adlamrub-telegram`. Set `ADLAMRUB_TELEGRAM_STATE` to choose a state file. Run one polling bot per token.

In the Telegram chat, send `/new Project notes` and a regular message. The bot replies with the session and run UUIDs and sends the final result. Run `adlamrub watch RUN_ID` in the CLI to follow the pending turn, or `adlamrub history SESSION_ID` to reopen it and send a follow-up. A direct `/task reminder <message>` grants the reminder tool for one run. Telegram also supports `web-search`, `calendar-read`, and `github-read` in `/task`, and the commands `/sessions`, `/session <UUID>`, `/history`, `/watch [run UUID]`, `/status [run UUID]`, and `/cancel [run UUID]`. Use a separate session for private material you would not send to Telegram. [Scope reference](security.md#run-permissions)

## Build and run the Tauri GUI

Install the host dependencies listed by Tauri. Use Node 22 and the Rust toolchain from CI. The bundled WebView interface shares one codebase across macOS, Linux, Windows, and Android. The GUI keeps the owner token in memory and remembers the server and selection for reconnecting. [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/)

```sh
cd apps/adlamrub-gui
npm ci
npm run tauri -- dev
```

Use `npm run tauri -- build` on each desktop platform to package the app. For Android, configure `JAVA_HOME`, `ANDROID_HOME`, and `NDK_HOME`, add the Rust Android targets, and initialize the generated Gradle project.

```sh
npm run tauri -- android init
icon_dir=$(mktemp -d)
npm run tauri -- icon src-tauri/icons/source.png --output "$icon_dir"
cp -R "$icon_dir/android/." src-tauri/gen/android/app/src/main/res/
CARGO_PROFILE_DEV_DEBUG=0 npm run tauri -- android build --apk --debug --target aarch64
```

For a local Android emulator, use `adb reverse tcp:8080 tcp:8080` and enter `http://127.0.0.1:8080` in the app. A device connecting remotely uses the hosted HTTPS origin. Open the Telegram session from the sidebar to read either channel's messages, submit a turn, and cancel a pending run. For a message that needs tools, choose the required scopes under **Tool access for this message**. An uncertain submission can be retried while the client stays open. After closing the client, check session history for the server's copy before resending.

## Try the simulated computer-use target

Set `ADLAMRUB_COMPUTER_FIXTURE=true` on the local backend and restart it. The GUI shows **Fixture device · Practice form (simulated)** under **Computer-use target**. Select it, ask the assistant to enter a sample note, review the exact input, and approve or stop the session. The fixture changes an in-memory form.

The channel smoke test enables the fixture and uses a deterministic model response. It covers the owner API and checks the target picker, approval preview, and one approved change when invoked with the GUI. [Computer-use contract](../contracts/computer-use-v1.md)

## Try the native macOS practice form

Use macOS 15.2 or later and an SDK that includes ScreenCaptureKit 15.2 APIs. Build the native companion and separate practice app, then start the local demo. The demo launches both apps and a native Rust backend with a deterministic loopback gateway.

```sh
sh apps/adlamrub-macos-control/build.sh
cargo build --locked -p adlamrub-agent
python3 -B tests/macos_computer_smoke.py
```

Open the Tauri app separately or pass the path to a desktop build using `--gui`. To start the GUI from source, run `npm --prefix apps/adlamrub-gui run tauri -- dev` in a separate terminal.

1. In **Adlamrub Computer Control**, use **Allow Accessibility** and enable this companion in **System Settings → Privacy & Security → Accessibility**. Use **Choose practice window** and select **Adlamrub Practice Form** in the macOS picker. The native companion shows the captured preview. If macOS requests Screen & System Audio Recording permission for the companion, follow its prompt and select the window again.
2. Connect the Adlamrub Tauri GUI to the loopback address with the temporary token printed by the demo. Create a session, refresh the target list, and choose **This Mac · Adlamrub Practice Form**. The selection lasts two minutes.
3. Submit the sample prompt printed by the demo. Review the window, field, and sample text in the GUI, then approve. The demo verifies the changed field using a second real Accessibility observation. **Stop control** revokes the run, and **Stop sharing** in the companion revokes the selected window. Close the two native apps when done.

Use `python3 -B tests/macos_computer_smoke.py --check-startup` to verify that the native companion accepts only its configured peer before window selection. This check requires an interactive desktop and does not prompt for Accessibility or capture access.

To use an existing local LiteLLM instead of the deterministic demo, run the native Rust backend on loopback with `ADLAMRUB_MAC_CONTROL_SOCKET` set to a fresh socket in a short, private directory. Launch the companion with `--socket PATH --agent-pid PID` after the backend starts. For this milestone the gateway may run in Docker and the backend and companion both run on the Mac. The capture preview stays local to the companion. The model receives the text and controls from Accessibility.

## Try the Windows and GNOME Wayland practice form

Build the native Rust backend on the desktop you intend to control and start the Tauri GUI as for the macOS demo. On Windows, use Windows 10 build 19041 or later and the .NET 8 SDK. Run these commands from the repo root in PowerShell.

```powershell
cargo build --locked -p adlamrub-agent
dotnet build apps/adlamrub-windows-control/Adlamrub.WindowsControl.csproj -o target/windows-control/companion
$companion = (Resolve-Path target/windows-control/companion/Adlamrub.WindowsControl.exe).Path
$command = ConvertTo-Json -Compress -InputObject @($companion)
python -B tests/native_computer_smoke.py --desktop-companion "$command"
```

On a GNOME Wayland session, install the GNOME portal backend, PipeWire, GStreamer PipeWire plugin, GTK 4 and AT-SPI introspection packages, and Python's GI and Cairo bindings. On Ubuntu with GNOME the relevant package names are shown below.

```sh
sudo apt install xdg-desktop-portal-gnome pipewire gstreamer1.0-pipewire \
  gstreamer1.0-plugins-base python3-gi python3-gi-cairo gir1.2-gtk-4.0 \
  gir1.2-atspi-2.0 gir1.2-gst-plugins-base-1.0 at-spi2-core
cargo build --locked -p adlamrub-agent
command_json=$(/usr/bin/python3 -c 'import json, pathlib; print(json.dumps(["/usr/bin/python3", "-B", str(pathlib.Path("apps/adlamrub-linux-control/companion.py").resolve())]))')
/usr/bin/python3 -B tests/native_computer_smoke.py --desktop-companion "$command_json"
```

1. In the native companion, choose the practice window. The companion opens a separate **Adlamrub Practice Form** window. Select that exact window in the system picker and wait for the companion to verify it.
2. Connect the Adlamrub GUI with the temporary address and token printed by the demo. Create a session, refresh the GUI's targets, and select the practice form.
3. Submit the printed sample prompt. Check the exact target, field and text, then approve. The demo verifies the value with a second native accessibility read. The companion's **Stop sharing** button revokes the selection.

The demo uses deterministic model responses and an isolated, temporary database. To test with LiteLLM instead, run the native backend on loopback with `ADLAMRUB_DESKTOP_COMPANION` set to the same command JSON. Use interpreter or executable paths you control. The GNOME companion reports the compositor's pointer and keyboard capabilities and offers field replacement and button activation through AT-SPI.

## Try the Android course practice form

Use Android 14 or later, JDK 21, Gradle 8.14, and Android SDK 35. Install both debug APKs on the same local development device or emulator. They must be signed with the same debug key.

```sh
gradle -p apps/adlamrub-android-control :course:assembleDebug :fixture:assembleDebug
adb devices
adb -s DEVICE_SERIAL install -r apps/adlamrub-android-control/fixture/build/outputs/apk/debug/fixture-debug.apk
adb -s DEVICE_SERIAL install -r apps/adlamrub-android-control/course/build/outputs/apk/debug/course-debug.apk
cargo build --locked -p adlamrub-agent
```

1. Open **Adlamrub Course Control** on the device. Use **Enable Practice Controls** to open Android's Accessibility settings, then enable **Adlamrub Practice Controls**.
2. Use **Enable local pairing**. Copy the one-time token into a private file on the development host. Start the local demo with that file and the serial from `adb devices`.

   ```sh
   python3 -B tests/native_computer_smoke.py --android-serial DEVICE_SERIAL \
     --android-pairing-file /path/to/private-pairing-token
   ```

3. Use **Open practice form** in the Android companion. Return to the companion through Recents so the fixture stays open. Choose **Start app capture**, then select **A single app** and **Adlamrub Practice Form** in Android's picker. Keep that form in the foreground. If the captured app's dimensions are indistinguishable from the whole display, put the practice form in split screen and select it again. [MediaProjection](https://developer.android.com/media/grow/media-projection)
4. Connect the Tauri GUI on the development host with the temporary API address and token from the demo. Select the practice target and submit the printed prompt. Review and approve the text entry, then separately review and approve the tap on **Save practice note**. The demo reads the field and save status back through Android Accessibility.

The relay uses a temporary loopback ADB forward to the paired app's Unix socket. The demo removes that forward on exit. **Stop sharing** in the companion or the Android system capture control revokes the active capture and pending input. To run the verification through the owner API on a disposable emulator, pass `--approve-emulator-fixture`. This still submits one exact approval per input.

The course and fixture modules build debug APKs only. The Tauri Android package carries no course Accessibility Service. Any Play build would be a separate decision with screen assistance and supported app intents. [Play Accessibility API policy](https://support.google.com/googleplay/android-developer/answer/10964491)

## Verify computer-use rejection

Run the native practice demo with `--safety-checks` and leave the selected fixture's note empty. The harness checks Deny, a replaced snapshot, and Stop through the owner API. It reads the actual field after each case. The Stop case also attempts to approve the outstanding review and expects HTTP 409.

For a desktop picker run, add `--owner-loss window` while the approval is pending. On GNOME, use the fixture’s **Replace practice window** button. It moves the form and its current value into a new native window. On macOS and Windows, minimize the fixture. Add `--owner-loss revoke` in a separate run to revoke system capture or Accessibility access while the fixture stays open. The harness waits for the selected target to disappear, submits the reviewed action, and asks the operator to check the field.

For Android, start the native demo on a disposable emulator with the practice and course apps visible in split screen. Complete Android's consent UI as usual and pass `--safety-checks --approve-emulator-fixture` along with the existing pairing arguments. The harness exercises an actual active-window switch and revokes the course Accessibility Service. It reads the fixture independently through Android UI Automator after revocation.

On Linux, `tests/linux_accessibility_smoke.py` also checks real GTK and AT-SPI controls under Wayland with a controlled capture gate. It tests replaced snapshots, changed values and windows, a closed capture gate, Stop before a button tap, and a disconnected pipe. GNOME's ScreenCast portal can be checked separately using the native picker demo.

## Use voice input

Run the free CPU transcription overlay with the default local chat stack. The first start downloads Speaches and the multilingual Whisper Tiny model. Audio stays on the backend and its private model services. The client receives a draft, and submitting it is a separate action.

```sh
docker compose -f compose.yaml -f compose.voice.yaml up -d litellm speaches
sh deploy/create-gateway-key.sh --voice
docker compose -f compose.yaml -f compose.voice.yaml up -d
```

In the macOS, Linux, Windows, or Android GUI, reconnect and choose **Voice** in the composer. Grant microphone access in the OS. The app sends in-memory audio snapshots to the configured transcription service and shows the transcript as it returns. Choose **Stop and send** to submit the final transcript, or **Discard** to stop without submitting a message. At the 25-second limit, the transcript goes to the draft for review. Linux desktop builds require the ALSA development package (`libasound2-dev` on Ubuntu). Use a bundled macOS app for the standard privacy prompt. [Local transcription provider](https://speaches.ai/installation/) · [LiteLLM transcription API](https://docs.litellm.ai/docs/audio_transcription)

## Register local Bluetooth devices

On the Mac running the Bluetooth companion, open **Devices**, enter the name you want to use in chat, and paste a single JSON credential object or `TuyaBLEDeviceCredentials(...)` block. Keep the device nearby and choose **Verify and save**. Use **Edit** on an existing device to change its name. Leave the credential field blank for a rename or paste a replacement block to verify and save both changes. The companion stores the block in that Mac's non-synchronizing Keychain. [Apple Keychain synchronization](https://developer.apple.com/documentation/security/ksecattrsynchronizable)

Build the companion using the Swift sources from your SmartLock checkout. Start the native loopback backend with `ADLAMRUB_LOCAL_BLE_DRIVER` set to the resulting executable path.

```sh
runner=$(ADLAMRUB_TUYA_SWIFT_SOURCE=/path/to/SmartLock/SmartLock sh apps/adlamrub-cubetouch/build-macos-ble.sh)
export ADLAMRUB_LOCAL_BLE_DRIVER="$runner"
```

The local GUI discovers the development bundle or the companion installed under `/Applications` or `~/Applications`. You can also launch the GUI with the same driver path in its environment. Use a stable signing identity for distributed builds.

Ask “Press Desk button” or “Lock Entry lock.” The app shows the assigned name and exact action before the helper reads the device credential. Named actions support CubeTouch press and the SmartLock SDK's `jtmspro` lock profile. CLI calls can request the `ble-devices` scope.

Ask “Rename Desk button to Lights” to review an exact rename, or “Update the credentials for Lights” to open its local editor after approval. Enter replacement credentials only in Devices. The model gets the device name and update status. Start a new run after a rename to use the new name.

### Use a separate device chat

On a client with the Bluetooth companion, paste the complete credential block into chat and append `Call it "ClickerFlicker" and activate it.` Adlamrub opens a separate local chat and an enrollment review. Select **Verify and save**, then confirm **Press once** in the device chat. Ask “Do it again” in that chat to request a fresh approval using the saved registration. You can reopen the chat from the sidebar while disconnected.

Bluetooth credentials stay in the native vault. The local client stores the reviewed actions and results in its own chat history. Adlamrub currently uses the macOS companion for direct CubeTouch and supported Bluetooth lock actions.

Start the free local device model on the computer with the Bluetooth companion:

```sh
./deploy/start-device-model.sh
```

This starts an authenticated loopback LiteLLM gateway at port 4401 with the existing Qwen3 4B Instruct model in Ollama. The device chat uses native model tool calling to interpret requests and references such as “do it again.” The model receives the current text, public device names and types, and the previous reviewed action. The client validates one proposed tool call, then waits for exact approval before accessing the actual device. Raw credentials, vault IDs, and the Bluetooth chat stay off the VPS. A stopped gateway prevents new Bluetooth proposals. [Qwen3 4B Instruct](https://ollama.com/library/qwen3:4b-instruct) · [LiteLLM Ollama provider](https://docs.litellm.ai/docs/providers/ollama)

The stack reuses the default Compose model volume. For an existing volume with a different name, set `ADLAMRUB_DEVICE_MODEL_VOLUME` when starting it to avoid a second model download. The launcher creates the local gateway key under `~/.config/adlamrub/device-model.env` and waits for the model to load. The desktop app reads the same key file automatically.

Asking the GUI to turn on a configured Home Assistant light, or requesting a press explicitly over Wi-Fi, opens an **IoT** chat on the connected server. The client sends only the normalized request with the scope needed for that action. The server resolves its configured device and authenticates to the bridge after approval, using its configured credential.

## Use a CubeTouch bridge

The model can propose a CubeTouch press when the connected server has a bridge configured. The native nearby scanner and Tuya BLE device credentials identify the physical device. The button entity and bridge access token configure the assistant's actuation route.

Expose your own CubeTouch as a dedicated Home Assistant `button` entity on a trusted HTTPS instance reachable from the backend. Add `.env.cubetouch` with `ADLAMRUB_CUBETOUCH_BRIDGE_ORIGIN`, `ADLAMRUB_CUBETOUCH_BRIDGE_TOKEN`, `ADLAMRUB_CUBETOUCH_ENTITY`, and optionally `ADLAMRUB_CUBETOUCH_LABEL`. Start the stack with `-f compose.cubetouch.yaml` alongside `-f compose.yaml`. The configured token belongs on the backend. [Home Assistant REST API](https://contributors.home-assistant.io/core/internals/rest-api/) · [Button integration](https://www.home-assistant.io/integrations/button/)

Ask the assistant to press your CubeTouch. Review the bridge origin and the exact button entity in the chat before approving. The tool issues one authenticated `button.press` request per consumed approval. A success means the bridge accepted the request. Inspect the physical device to verify movement.

For light control, configure `ADLAMRUB_LIGHT_BRIDGE_ORIGIN`, `ADLAMRUB_LIGHT_BRIDGE_TOKEN`, and `ADLAMRUB_LIGHT_ENTITY` for one Home Assistant `light.*` entity. Optionally set `ADLAMRUB_LIGHT_LABEL` to its friendly name. Put these settings in the native backend environment or `.env.cubetouch` when using the Compose override. Ask to turn the light on or off and review the exact entity and state in chat. [Home Assistant REST API](https://contributors.home-assistant.io/core/internals/rest-api/)

For nearby KNOT discovery through the Swift SDK, build with `ADLAMRUB_QPID_SWIFT_SDK=/path/to/Q-PID sh apps/adlamrub-cubetouch/build-macos.sh`. Set `ADLAMRUB_CUBETOUCH_APP` to the absolute app bundle path before launching the macOS GUI, or open the companion directly. An iOS host can link `AdlamrubCubeTouch`, embed `CubeTouchView`, and declare `NSBluetoothAlwaysUsageDescription`. On Android, set `ADLAMRUB_QPID_ANDROID_SDK=/path/to/QPID` while building the Tauri APK to enable its native **Nearby CubeTouch** panel. The native panels use KNOT's beta directory for discovery. The documented beta endpoint uses unauthenticated BLE, so the actuating tool uses the authenticated bridge.

### Run one approved press over Bluetooth on macOS

Run the Rust backend directly on the Mac and point it at your LiteLLM gateway. The local bridge listens on loopback and uses the Swift Tuya implementation from the SmartLock checkout. Supply a JSON object with `mac`, `uuid`, `localKey`, `deviceId`, `category`, `productId`, and `deviceName` on standard input from a private location outside the repo. Give both the bridge and the backend the same private `ADLAMRUB_CUBETOUCH_BRIDGE_TOKEN` of at least 32 ASCII characters. The Tuya credentials go only to the bridge.

```sh
runner=$(ADLAMRUB_TUYA_SWIFT_SOURCE=/path/to/SmartLock/SmartLock sh apps/adlamrub-cubetouch/build-macos-ble.sh)
"$runner" --probe < /path/to/private/fingerbot.json
python3 deploy/cubetouch-local-bridge.py --runner "$runner" --port 8784 < /path/to/private/fingerbot.json
```

Grant Bluetooth permission if macOS requests it. The probe checks the device's encrypted reply and prints the Mac's Bluetooth identifier for the device. Add that value as `peripheralId` in the private JSON to bind subsequent connections to the verified device. Set `ADLAMRUB_CUBETOUCH_BRIDGE_ORIGIN=http://127.0.0.1:8784`, `ADLAMRUB_CUBETOUCH_ENTITY=button.fingerbot`, and `ADLAMRUB_CUBETOUCH_LABEL=Fingerbot` in the native backend environment. Ask the agent to press the Fingerbot once. The approval shows the button and the local bridge address. The bridge accepts one request per launch and records whether the device acknowledged it.

Use `"$runner" --status < /path/to/private/fingerbot.json` to read the current mode and trigger without moving the device. The bridge checks push mode before sending a press. For the `kg` Fingerbot Plus, it uses its dedicated push datapoint and records the trigger state the device reports. Arm travel still requires a physical check. [Fingerbot Plus BLE mapping](https://github.com/ha-tuya-ble/ha_tuya_ble/blob/main/custom_components/tuya_ble/button.py#L180-L194)

Use your session ID for `session`, the submitted run ID for `run`, and the pending approval ID for `approval`.

```sh
adlamrub send "$session" "Press my Fingerbot once." --tool-access cubetouch
adlamrub approvals "$run"
# Review the pending action before continuing.
adlamrub approve "$run" "$approval"
adlamrub watch "$run"
```

## Enable local visual reasoning

Computer use defaults to accessibility observations and the existing text model. The optional local overlay adds `adlamrub-vision` for `qwen3-vl:2b-instruct` and pulls it into the Ollama model volume. The model takes about 1.9 GB on disk. [Ollama Qwen3-VL](https://ollama.com/library/qwen3-vl:2b-instruct)

```sh
docker compose -f compose.yaml -f compose.vision.yaml up -d litellm
sh deploy/create-gateway-key.sh --vision
docker compose -f compose.yaml -f compose.vision.yaml up -d --build
```

For the native macOS companion, use the same picker and owner approval flow. Run the native backend against a loopback LiteLLM listener that serves the local alias and set `ADLAMRUB_VISION_ALIAS=adlamrub-vision` on that backend. When an adapter supplies a valid PNG, only the next completion uses the vision alias. The approval still addresses the exact element from the same accessibility snapshot. Adapters without PNG support use the text path.

The deterministic smoke test needs no model download. It renders a practice screenshot in memory and checks the text-only route, invalid-frame fallback, vision route, exact approval, and SQLite retention.

```sh
cargo build --locked -p adlamrub-agent
python3 -B tests/vision_smoke.py
```

For a real-model benchmark, run native Ollama on the Mac and give LiteLLM both `adlamrub-chat` and `adlamrub-vision` aliases. Both may point to Qwen3-VL for a single-model benchmark. Launch the test against that gateway. The process ID is the native Ollama server PID and the key file contains only its LiteLLM inference key.

```sh
python3 -B tests/vision_smoke.py \
  --gateway http://127.0.0.1:4000/v1 --gateway-key-file /path/to/local-gateway-key \
  --ollama-pid OLLAMA_SERVER_PID --repetitions 3
```

The benchmark reports the vision gateway call, the time from submission to the exact proposal, the full approved round trip, and the peak summed RSS for Ollama and its child processes. The screenshot is synthetic. No macOS capture permission is required for this test.

Measured on an Apple M3 Pro with 18 GiB of unified memory, native Ollama 0.40.21, LiteLLM 1.108.21, and a 4,096-token context. Both gateway aliases used `qwen3-vl:2b-instruct`. The first run includes model loading in the initial text turn.

| Run | Vision gateway call | Submit to proposal | Submit to finish | Peak Ollama process-tree RSS |
| --- | ---: | ---: | ---: | ---: |
| Cold | 4.93 s | 9.93 s | 10.66 s | 2,895 MiB |
| Warm 1 | 4.69 s | 5.01 s | 5.53 s | 2,932 MiB |
| Warm 2 | 4.44 s | 4.76 s | 5.18 s | 3,126 MiB |

All three runs read the image-only code, proposed the exact text entry, and applied it after approval. Timing uses automated fixture approval and excludes human review and the macOS picker.

## Save a file on the desktop device

Ask Adlamrub to create a text file on your Desktop or in a folder you name. Review the folder, file name, and contents, then use **Save once** in the desktop app. The app creates the file on that computer and the assistant waits for its report. If a file already exists, choose another name. A Telegram or CLI task can request the same review. Open its conversation on the intended computer to save the file. Telegram only offers tools automatically for a direct message from the owner.

## Verify the handoff

The smoke test starts the real Rust backend, CLI, and bot against local Telegram and gateway fixtures. It checks owner filtering, retries, shared session history, status polling, cancellation, and reconnect. Each GUI lane runs the same steps in the platform's actual WebView before packaging its build. [Client CI workflow](../.github/workflows/channels.yaml)

```sh
cargo build --locked -p adlamrub-agent -p adlamrub-channels
python3 tests/channels_smoke.py
```

For the desktop WebView test, build with `npm run tauri -- build --debug --no-bundle --features smoke-test` and pass its binary to `python3 tests/channels_smoke.py --gui PATH`. On headless Linux, run the test under `dbus-run-session -- xvfb-run -a`. For Android, add `--features smoke-test` to the APK build command and call the same script with `--apk PATH` while an emulator is connected.
