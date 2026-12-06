# Computer-use contract v1

This contract is additive to the owner API. The first adapter simulates a practice form in memory. It is opt-in with `ADLAMRUB_COMPUTER_FIXTURE=true` and is labeled **simulated** in the target picker and approval preview.

## Owner API

| Operation | Contract |
| --- | --- |
| Select a target | `GET /v1/control/targets` returns available device and window pairs. Treat their IDs as opaque. An empty list means no target can be selected. |
| Start a run | `POST /v1/sessions/{session_id}/computer-runs` accepts `input`, `channel`, and `selection: {device_id, target_id}`. Send an `Idempotency-Key` and an independent, random 32-byte hex secret in `X-Adlamrub-Control-Token`. The response contains the existing `Run` snapshot and a control session with `id`, `run_id`, `target`, `expires_at`, and `status`. |
| Review and decide | Use the existing `GET /v1/runs/{run_id}/approvals` and `POST /v1/runs/{run_id}/approvals/{approval_id}` with the same control token. The GUI displays the selected device, window, control, and exact click or replacement text. The decision body contains only `decision`. A computer-use run exposes its current review while the session is active. |
| Check or stop | `GET /v1/runs/{run_id}/control` returns control session metadata. `POST /v1/runs/{run_id}/control/stop` revokes control and requests run cancellation. Either operation uses the owner bearer token. |

A control session is bound permanently to one run and one selected device and window. It is active for up to 120 seconds from submission, including queue time. A review lasts up to 30 seconds within that lease. Cancellation, Stop, completion, or restart closes the session. A matching submission retry returns the original run and binding. It uses the original control token while the lease is active and cannot reopen a stopped session. The regular run and approval API also continue to support existing clients.

## Agent tool contract

| Tool | Input | Result |
| --- | --- | --- |
| `computer_observe` | Empty object | `snapshot_id`, target `selection`, and up to 32 accessible controls. Each control has an opaque ID, role, label, optional current value, and supported input kinds. Results are limited to 4 KiB of JSON. |
| `computer_propose` | `snapshot_id`, `element_id`, and one `input` | Waits for the owner's decision. Returns `{"status":"applied"}` only after the adapter applies the exact approved input. |
| `computer_stop` | Empty object | Stops observation and input immediately and returns `{"status":"stopped"}`. The agent can finish the turn with its remaining run budget. |

The two input variants are `{"kind":"click"}` and `{"kind":"type_text","text":"sample"}`. Text entry replaces the selected field's value. It accepts 1–512 UTF-8 bytes without control characters. The worker consumes each approval before dispatch, invalidates the snapshot after an attempt, and requires a fresh observation for another action. Stale or unsupported controls return `control_target_stale`. A stopped lease returns `control_closed`. Denied or expired reviews produce zero input. Clients should re-observe after an uncertain result.

Owner Stop and Cancel revoke in-flight computer-use permits before the backend waits for a database update or device cleanup. Each adapter checks the current target and observed control immediately before calling the OS. If an OS call already began when revocation reached the adapter, its result may be uncertain. [Native rejection checks](../deploy/clients.md#verify-computer-use-rejection)

## Device adapter boundary

The Rust `ComputerAdapter` exposes a catalog of owner-selected targets and opens a run-scoped `DeviceSession`. A session implements `observe`, `execute`, and `stop`. At the point of input the adapter checks the live device lease, selected window, latest snapshot, and element. It also checks the `ExecutionPermit` for revocation and expiry. An adapter can withhold an input kind for any control it cannot address reliably. Real adapters also need local user consent, a trusted connection to the paired device, and exclusion of password and system security controls. The fixture implements the same validation with an in-memory form and simulated window identity.

Computer-use runs advertise only these three tools and use isolated, in-memory model context. SQLite retains the owner-authored prompt, run status, selected target metadata, and an input-count outcome. The backend keeps snapshots, approval payloads, text entered as a tool argument, and model replies out of its persisted tool transcript and memory index. It sends model-visible observations through the configured gateway. Control tokens stay in memory. UI labels and values are untrusted model input. This profile is for local fixture testing. [OpenAPI](openapi.yaml)

## macOS practice adapter

On macOS 15.2 or later, the local Swift companion uses the ScreenCaptureKit system picker to share one practice window and keeps the captured preview in memory. It uses Accessibility to return and address the practice form controls. It serves the native Rust backend over a private Unix socket restricted to the configured backend PID and current user. The backend must listen on loopback. A transport timeout after dispatch is an uncertain result and requires a fresh run or observation. [Local macOS demo](../deploy/clients.md#try-the-native-macos-practice-form)

## Windows and GNOME Wayland practice adapters

The loopback Rust backend launches the companion with private process pipes. Both companions launch their own practice app and require its per-launch marker in a fresh frame from the system picker. The companion verifies the practice process, native window and element identity, current value, and permit before invoking the selected Accessibility action. Captured pixels stay in the companion. The model receives only the accessible controls and values already defined by v1.

Windows uses Windows Graphics Capture and UI Automation Value and Invoke patterns. GNOME Wayland uses the ScreenCast portal, PipeWire through GStreamer, and AT-SPI EditableText and Action. Wayland probes the portal's window capture, keyboard, and pointer capability flags. Both adapters expose element actions only. Neither picker supplies a verified mapping from the approved Accessibility element to a coordinate input destination. [Windows picker](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture.graphicscapturepicker) · [ScreenCast portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html) · [RemoteDesktop capabilities](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)

The pipe protocol is private to the backend and companion. A broken pipe or lost response after dispatch invalidates that bridge and requires restarting the native backend before another run. The owner API remains the same. [Native practice demo](../deploy/clients.md#try-the-windows-and-gnome-wayland-practice-form)

## Android course practice adapter

The sideloaded Kotlin companion on Android 14 or later uses one-use MediaProjection consent and a capture foreground service. It verifies fresh frames from the separate, signature-matched fixture and accepts only a captured region whose dimensions differ from the whole display. The fixture's Accessibility window, resource IDs, current value, and approval are revalidated before setting text or activating its button. Input uses Accessibility element actions. Captured frames stay on the device.

The local desktop backend speaks the unchanged v1 protocol through a process-pipe relay on a short-lived, one-time-paired ADB forward. The device companion accepts only the local ADB peer and paired host request stream. Capture revocation and bridge closure invalidate the control session. The course adapter lives in a separate debug-only APK. [Android course demo](../deploy/clients.md#try-the-android-course-practice-form)

## Optional visual observations

The owner API and native tool schemas are unchanged. An opted-in desktop companion can return a private `screenshot_png` field alongside the matching accessibility observation. The backend accepts one base64 PNG up to 192 KiB encoded and 640 pixels per side. It sends the PNG as a separate image content part on the next completion through the local `adlamrub-vision` alias. The tool result still contains only the accessibility observation. The backend discards the image after that request or when the observation is cleared. Unsupported adapters and invalid images keep the text route. [Local vision and benchmark](../deploy/clients.md#enable-local-visual-reasoning)
