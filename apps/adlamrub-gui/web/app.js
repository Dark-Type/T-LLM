const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const find = (name) => document.getElementById(name);
const fields = Object.fromEntries(
  ["server", "token", "connect", "disconnect", "connection", "connection-button",
   "connection-status", "sessions", "title", "refresh", "create", "messages",
   "session-title", "notice", "composer", "prompt", "send", "control-picker", "show-sessions",
   "control-target", "voice-preview", "voice-state", "transcript", "record", "record-label", "discard-voice", "cube"].map((name) => [name, find(name)])
);
const pendingByOrigin = new Map();
const previousStoragePrefix = [..."adlamrub"].reverse().join("") + ".";
const terminal = new Set(["succeeded", "failed", "cancelled"]);
const statusNames = {
  queued: "Queued", running: "Running", cancelling: "Cancelling",
  succeeded: "Completed", failed: "Failed", cancelled: "Cancelled"
};
const model = {
  server: "", sessions: [], selection: null, runs: [], connected: false,
  connecting: false, editing: true, sending: false, epoch: 0, timer: 0, delay: 1000,
  cancelling: new Set(), approvals: new Map(), deciding: new Set(), decided: new Set(),
  targets: [], controls: new Map(), stopping: new Set(), cubeControl: false, sessionsOpen: false, localFileSupported: false
};
model.deviceManagementSupported = false;
let deviceChats;
function hasDeviceCredentials(input) {
  return /\blocal_?key["']?\s*[:=]/i.test(input) || /\bTuyaBLEDeviceCredentials\s*\(/i.test(input);
}
let routeDeviceEnrollment = () => notice("Open Devices on the Mac with the Bluetooth companion.");
void invoke("local_file_supported").then((supported) => { model.localFileSupported = supported; render(); }).catch(() => {});
const voice = {enabled: false, stage: "idle", version: 0, timer: 0, preview: 0, text: ""};

function getStored(key, fallback) {
  try {
    const stored = localStorage.getItem("adlamrub." + key);
    if (stored !== null) return JSON.parse(stored) ?? fallback;
    const previous = localStorage.getItem(previousStoragePrefix + key);
    if (previous === null) return fallback;
    const value = JSON.parse(previous) ?? fallback;
    setStored(key, value);
    return value;
  } catch {
    return fallback;
  }
}

function setStored(key, value) {
  try {
    localStorage.setItem("adlamrub." + key, JSON.stringify(value));
  } catch {
    // Keep the current session usable when webview storage is unavailable.
  }
}

function originKey(kind) {
  return kind + "." + model.server;
}

function resetControlTarget() {
  fields["control-target"].value = "";
}

function setControlTargets(targets) {
  const prior = model.targets[fields["control-target"].value];
  model.targets = targets;
  const options = targets.map((target, index) => {
    const label = target.device_label + " · " + target.window_label + (target.simulated ? " (simulated)" : "");
    const option = node("option", label);
    option.value = String(index);
    return option;
  });
  const chat = node("option", "Chat");
  chat.value = "";
  fields["control-target"].replaceChildren(chat, ...options);
  if (prior) {
    const matching = targets.findIndex((target) =>
      target.device_id === prior.device_id && target.target_id === prior.target_id);
    if (matching >= 0) fields["control-target"].value = String(matching);
  }
}

function clearLegacyDrafts() {
  try {
    for (let index = localStorage.length - 1; index >= 0; index--) {
      const key = localStorage.key(index);
      if (key?.startsWith("adlamrub.pending.") || key?.startsWith(previousStoragePrefix + "pending.")) {
        localStorage.removeItem(key);
      }
    }
  } catch {
    // Storage can be disabled by the webview.
  }
}

function notice(text = "") {
  fields.notice.hidden = !text;
  fields.notice.textContent = text;
}

function describe(error) {
  return error?.message || String(error);
}

function newKey() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) =>
    byte.toString(16).padStart(2, "0")
  ).join("");
}

function node(tag, text, css) {
  const element = document.createElement(tag);
  if (text !== undefined) element.textContent = text;
  if (css) element.className = css;
  return element;
}

function render() {
  const local = deviceChats?.get(model.selection);
  document.querySelector(".sidebar").dataset.expanded = model.sessionsOpen;
  fields["show-sessions"].setAttribute("aria-expanded", model.sessionsOpen);
  fields.connection.hidden = !model.editing;
  fields["connection-button"].hidden = !model.connected && !local;
  fields.disconnect.hidden = !model.connected;
  fields.connect.disabled = model.connecting;
  fields.connect.textContent = model.connected ? "Reconnect" : "Connect";
  fields.refresh.disabled = !model.connected;
  fields.title.disabled = !model.connected || model.sending;
  fields.create.disabled = !model.connected || model.sending;
  fields.composer.hidden = model.editing || !model.selection;
  fields.send.disabled = model.sending || (!model.connected && !local) || voice.stage !== "idle";
  renderVoice();
  fields.record.hidden = Boolean(local);
  fields["control-picker"].hidden = Boolean(local) || model.targets.length === 0;
  fields["control-target"].disabled = fields.send.disabled;
  fields.messages.hidden = model.editing || (!model.connected && !local);

  const sessions = document.createDocumentFragment();
  for (const session of [...model.sessions, ...(deviceChats?.all() ?? [])].reverse()) {
    const button = node("button", session.title, "session-option");
    button.type = "button";
    button.dataset.session = session.id;
    button.title = session.title;
    if (session.id === model.selection) button.setAttribute("aria-current", "true");
    sessions.append(button);
  }
  fields.sessions.replaceChildren(sessions);
  fields["session-title"].textContent =
    local?.title || model.sessions.find((session) => session.id === model.selection)?.title || "Assistant";
  fields["connection-status"].textContent = local ? "On this device" : model.connectionStatus || "Offline";
  fields["connection-status"].dataset.local = Boolean(local);
  fields.prompt.placeholder = local ? "Ask about a device or repeat an action…" : "Ask your assistant…";

  if (model.editing || (!model.connected && !local)) return;
  const messages = node("div", undefined, "timeline");
  if (local) deviceChats.render(local, messages);
  else {
    if (!model.runs.length) messages.append(renderWelcome());
    for (const run of model.runs) messages.append(renderRun(run));
  }
  const nearBottom = fields.messages.scrollHeight - fields.messages.scrollTop - fields.messages.clientHeight < 80;
  fields.messages.replaceChildren(messages);
  if (nearBottom) fields.messages.scrollTop = fields.messages.scrollHeight;
}

function renderVoice() {
  const {stage, text} = voice;
  const labels = {idle: "Voice", starting: "Opening mic…", recording: "Stop and send", transcribing: "Transcribing…", discarding: "Discarding…"};
  const hints = {starting: "Waiting for the microphone", recording: "Listening · Stop and send when ready", transcribing: "Finishing the transcript", discarding: "Discarding the recording"};
  fields.record.dataset.stage = stage;
  fields.record.disabled = model.sending || ["starting", "transcribing", "discarding"].includes(stage);
  fields.record.setAttribute("aria-label", stage === "idle" ? "Record voice" : labels[stage]);
  fields["record-label"].textContent = labels[stage];
  fields["voice-preview"].hidden = stage === "idle";
  fields["voice-state"].textContent = hints[stage] || "";
  fields.transcript.textContent = text;
  fields.transcript.scrollTop = fields.transcript.scrollHeight;
  fields["discard-voice"].hidden = !["starting", "recording", "transcribing"].includes(stage);
  fields.prompt.hidden = stage !== "idle";
}

function renderWelcome() {
  const welcome = node("section", undefined, "welcome");
  if (!model.selection) {
    const create = node("button", "Start a chat", "primary");
    create.type = "button";
    create.addEventListener("click", () => void pendingMutation("create_session", { title: "New chat", key: newKey() }));
    const actions = node("div", undefined, "suggestions");
    actions.append(create);
    welcome.append(node("h3", "Start a conversation"), actions);
    return welcome;
  }
  const mark = node("span", undefined, "brand-mark");
  mark.setAttribute("aria-hidden", "true");
  welcome.append(mark, node("h3", "How can I help?"));
  welcome.append(node("p", "Type or speak a request. You’ll see an approval here when a tool is needed.", "muted"));
  const actions = node("div", undefined, "suggestions");
  const prompts = [
    ["Ask a question", "Help me think through "],
    ["Set a reminder", "Remind me to "],
  ];
  if (model.cubeControl) prompts.unshift(["Use CubeTouch", "Press my CubeTouch once."]);
  for (const [label, draft] of prompts) {
    const button = node("button", label);
    button.type = "button";
    button.addEventListener("click", () => {
      if (voice.stage !== "idle" || model.sending) return;
      if (!fields.prompt.value.trim()) fields.prompt.value = draft;
      fields.prompt.focus();
    });
    actions.append(button);
  }
  welcome.append(actions);
  return welcome;
}

function renderRun(run) {
  const turn = node("article", undefined, "turn");
  turn.dataset.run = run.id;
  turn.dataset.status = run.status;
  const user = node("p", run.input, "user-message");
  const reply = node("div", undefined, "reply");
  const header = node("div", undefined, "reply-header");
  const mark = node("span", undefined, "brand-mark");
  mark.setAttribute("aria-hidden", "true");
  const meta = node("div", undefined, "run-meta");
  if (run.status !== "succeeded") meta.append(node("span", statusNames[run.status] || run.status));
  if (run.channel !== "desktop" && run.channel !== "android") meta.append(node("span", run.channel));
  const control = model.controls.get(run.id);
  if (control) {
    const target = control.target;
    meta.append(node("span", target.window_label + (target.simulated ? " (simulated)" : "")));
    if (control.status === "active" && !terminal.has(run.status)) {
      const stop = node("button", "Stop control", "cancel");
      stop.type = "button";
      stop.dataset.stopControl = run.id;
      stop.disabled = model.stopping.has(run.id);
      meta.append(stop);
    }
  }
  if (!terminal.has(run.status)) {
    const cancel = node("button", "Cancel", "cancel");
    cancel.type = "button";
    cancel.dataset.cancel = run.id;
    cancel.disabled = run.status === "cancelling" || model.cancelling.has(run.id);
    meta.append(cancel);
  }
  const body = run.output || run.error?.message;
  header.append(mark, node("strong", "adlamrub"), meta);
  reply.append(header);
  if (body) reply.append(node("p", body, "reply-body"));
  const approval = model.approvals.get(run.id);
  if (run.status === "running" && approval && !model.decided.has(approval.id) &&
      !model.stopping.has(run.id) && !model.cancelling.has(run.id) && control?.status !== "stopped") {
    reply.append(renderApproval(approval));
  }
  turn.append(user, reply);
  return turn;
}

function toolReview({tool, arguments: args}) {
  switch (tool) {
    case "mcp__workspace__tree":
      return ["List workspace files?", [["Folder", !args.path || args.path === "." ? "Workspace root" : args.path], ["Depth", args.depth ?? 2]]];
    case "mcp__workspace__read_text":
      return ["Read this workspace file?", [["File", args.path]]];
    case "mcp__workspace__instructions":
      return ["Read the workspace instructions?", [["For", args.path === "." ? "Workspace root" : args.path]]];
    case "mcp__workspace__skills_list":
      return ["List workspace skills?", []];
    case "mcp__workspace__skill_activate":
      return ["Load this workspace skill?", [["Skill", args.name]]];
    case "compile_saved_rust":
      return ["Compile this saved Rust file in Linux?",
        [["File", args.file?.name], ["Network", args.network], ["Time limit", args.timeout_seconds + " seconds"]], true];
    case "web_search":
      return ["Search the web?", [["Query sent to search", args.query], ["Results", args.limit]]];
    case "github_repository":
      return ["Look up this GitHub repository?", [["Repository", args.owner + "/" + args.repo]]];
    case "github_issue":
      return ["Read this GitHub issue?", [["Issue", args.owner + "/" + args.repo + " #" + args.number]]];
    case "personal_calendar_events":
    case "external_calendar_events":
      return [tool === "personal_calendar_events" ? "Read your calendar?" : "Read the external calendar?",
        [["From", args.start], ["Until", args.end], ["Events", args.limit]]];
    default:
      return ["Use an external tool?", [["Tool", tool]], true];
  }
}

function actionReview(action) {
  switch (action.kind) {
    case "tool_use": return toolReview(action);
    case "workspace_folder":
      return ["Allow read access to this folder?", [["Folder", action.path], ["Access", "Read-only for this request"]]];
    case "file_edit":
      return ["Apply this file edit?", [["File", action.path]], true];
    case "client_file_create":
      return ["Save this file on your device?", [["Folder", action.file.folder === "~" ? "Home folder (~)" : action.file.folder], ["File", action.file.name]], true];
    case "client_cube_touch_press":
      return ["Press this CubeTouch once?", [["Device", action.device.name], ["Connection", "Bluetooth on this Mac"]]];
    case "shell_command":
      return [action.destructive ? "Review destructive command" : "Run this command in the sandbox?",
        [["Command", action.command], ["Folder", action.cwd], ["Input files", action.input_files?.join("\n")], ["Network", action.network], ["Time limit", action.timeout_seconds + " seconds"]]];
    case "reminder":
      return ["Schedule a Telegram reminder?",
        [["Message", action.message], ["When", new Date(action.due_at).toLocaleString()], ["Telegram chat", action.telegram_chat_id]]];
    case "computer_input":
      return ["Use the selected window?",
        [["Window", action.target.window_label], ["Control", action.element.label]], true];
    case "ble_device_action": {
      const titles = { press: "Press this CubeTouch once?", lock: "Lock this device?", unlock: "Unlock this device?" };
      return [titles[action.action] || "Review the Bluetooth action", [["Device", action.device_name]]];
    }
    case "ble_device_rename":
      return ["Rename this Bluetooth device?", [["Current name", action.device_name], ["New name", action.new_name]]];
    case "ble_device_credentials":
      return ["Open the local credentials editor?", [["Device", action.device_name], ["Where to enter them", "Devices on the Bluetooth host"]]];
    case "cube_touch_press":
    case "light_set":
      return [action.kind === "cube_touch_press" ? "Press CubeTouch once?" : "Turn this light " + action.state + "?",
        [["Device", action.device_label], ["Entity", action.entity_id], ["Bridge", action.bridge_origin]]];
    default:
      return ["Review this action", [], true];
  }
}

function renderApproval(approval) {
  const review = node("section", undefined, "approval");
  const action = approval.action;
  const destructive = action.kind === "shell_command" && action.destructive;
  review.classList.toggle("destructive", Boolean(destructive));
  const [title, facts, expand] = actionReview(action);
  review.append(node("h3", title));
  if (facts.length) {
    const summary = node("dl", undefined, "approval-facts");
    for (const [label, value] of facts) {
      if (value === undefined || value === null) continue;
      summary.append(node("dt", label), node("dd", visibleDetails(String(value))));
    }
    review.append(summary);
  }
  const previewData = action.kind === "computer_input" ? {
    device: action.target.device_label,
    window: action.target.window_label,
    simulated: action.target.simulated,
    element: action.element.label,
    current_text: action.element.value,
    input: action.proposal.input,
  } : action;
  const details = node("details");
  const preview = node("pre", visibleDetails(JSON.stringify(previewData, null, 2)));
  preview.tabIndex = 0;
  preview.setAttribute("aria-label", "Exact action details");
  details.append(node("summary", "Exact action details"), preview);
  details.open = Boolean(expand);
  review.append(details);
  let confirmation;
  if (destructive) {
    const label = node("label", undefined, "destructive-confirmation");
    confirmation = node("input");
    confirmation.type = "checkbox";
    confirmation.dataset.destructiveConfirmation = approval.id;
    label.append(confirmation, node("span", "I’ve reviewed the exact command and its potential data changes."));
    review.append(label);
  }
  const actions = node("div", undefined, "approval-actions");
  const localFile = action.kind === "client_file_create";
  const moveDevice = deviceChats?.requiresTransfer(action);
  if (localFile && !model.localFileSupported) {
    review.append(node("p", "Open this chat in the Adlamrub desktop app to review and save the file."));
  }
  if (moveDevice) {
    review.append(node("p", "Review this action in a separate device chat."));
  }
  const allow = localFile ? "Save once" : destructive ? "Run destructive command" : action.kind === "workspace_folder" ? "Allow reads" : "Approve once";
  for (const [decision, label] of [moveDevice ? ["move", "Move to device chat"] : ["approve", allow], ["deny", "Deny"]]) {
    if (localFile && decision === "approve" && !model.localFileSupported) continue;
    const button = node("button", label, decision === "deny" ? "cancel" : "primary");
    button.type = "button";
    button.dataset.approval = approval.id;
    button.dataset.runId = approval.run_id;
    button.dataset.decision = decision;
    const deciding = model.deciding.has(approval.id);
    button.disabled = deciding || (decision === "approve" && Boolean(confirmation));
    if (decision === "approve" && confirmation) {
      confirmation.disabled = deciding;
      confirmation.addEventListener("change", () => { button.disabled = !confirmation.checked; });
    }
    actions.append(button);
  }
  actions.append(node("small", "Expires at " + new Date(approval.expires_at).toLocaleTimeString()));
  review.append(actions);
  return review;
}

function visibleDetails(text) {
  return text.replace(/[\u007f-\u009f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/gu,
    (character) => "\\u" + character.codePointAt(0).toString(16).padStart(4, "0"));
}

function status(text) {
  model.connectionStatus = text;
  if (!deviceChats?.get(model.selection)) fields["connection-status"].textContent = text;
  fields["connection-status"].dataset.online = text === "Connected";
}

function mergeRun(run) {
  const index = model.runs.findIndex((item) => item.id === run.id);
  if (index === -1) model.runs.push(run);
  else {
    const current = model.runs[index];
    if (terminal.has(current.status) && !terminal.has(run.status)) return;
    if (current.status === "cancelling" && ["queued", "running"].includes(run.status)) return;
    if (current.status === "running" && run.status === "queued") return;
    model.runs[index] = run;
  }
}

function schedulePoll(delay = model.delay) {
  window.clearTimeout(model.timer);
  if (model.connected && model.runs.some((run) => !terminal.has(run.status))) {
    model.timer = window.setTimeout(poll, delay);
  }
}

async function poll() {
  const epoch = model.epoch;
  const pending = model.runs.filter((run) => !terminal.has(run.status));
  try {
    const updates = await Promise.all(pending.map(async ({ id }) => {
      const run = await invoke("poll_run", { id });
      const approvals = run.status === "running" ? await invoke("approvals", { run: id }).catch(() => []) : [];
      const control = model.controls.has(id) ? await invoke("poll_control", { run: id }).catch(() => null) : null;
      return [run, approvals.find((approval) => approval.status === "pending"), control];
    }));
    if (epoch !== model.epoch) return;
    let changed = false;
    for (const [run, approval, control] of updates) {
      const current = model.runs.find((item) => item.id === run.id);
      changed ||= JSON.stringify(current) !== JSON.stringify(run) || model.approvals.get(run.id)?.id !== approval?.id;
      mergeRun(run);
      if (approval) model.approvals.set(run.id, approval);
      else model.approvals.delete(run.id);
      if (control && model.controls.get(run.id)?.status !== control.status) {
        model.controls.set(run.id, control);
        changed = true;
      }
    }
    status("Connected");
    model.delay = 1000;
    if (changed) render();
  } catch (error) {
    if (epoch !== model.epoch) return;
    status("Reconnecting…");
    model.delay = Math.min(model.delay * 2, 10000);
    if (!error?.retryable) notice(describe(error));
  }
  schedulePoll();
}

async function select(id) {
  const local = deviceChats?.get(id);
  if (id !== model.selection) {
    void discardVoice();
    fields.prompt.value = "";
    resetControlTarget();
  }
  const epoch = ++model.epoch;
  window.clearTimeout(model.timer);
  model.selection = id;
  model.runs = [];
  model.approvals.clear();
  model.decided.clear();
  if (local) {
    model.editing = false;
    render();
    return;
  }
  setStored(originKey("selection"), id);
  render();
  if (!id) return;
  try {
    const history = await invoke("history", { session: id });
    if (epoch !== model.epoch) return;
    history.forEach(mergeRun);
    status("Connected");
    model.delay = 1000;
    render();
    schedulePoll(0);
  } catch (error) {
    if (epoch !== model.epoch) return;
    status("Reconnecting…");
    notice(describe(error));
  }
}

async function refresh() {
  const epoch = model.epoch;
  try {
    const [sessions, targets, cubeControl] = await Promise.all([
      invoke("sessions"),
      invoke("control_targets").catch(() => []),
      invoke("cube_control_enabled").catch(() => false),
    ]);
    if (epoch !== model.epoch || !model.connected) return;
    model.sessions = sessions;
    model.cubeControl = cubeControl;
    setControlTargets(targets);
    if (deviceChats?.get(model.selection)) {
      render();
      return;
    }
    const latest = sessions.at(-1)?.id ?? null;
    const available = sessions.some((session) => session.id === model.selection);
    await select(available ? model.selection : latest);
  } catch (error) {
    if (epoch !== model.epoch) return;
    status("Reconnecting…");
    notice(describe(error));
  }
}

async function connect(event) {
  event.preventDefault();
  if (model.connecting || model.sending) return;
  notice();
  model.connecting = true;
  render();
  const server = fields.server.value.trim().replace(/\/$/, "");
  try {
    await discardVoice();
    model.sessions = await invoke("connect", { server, token: fields.token.value.trim() });
    model.controls.clear();
    const [targets, cubeControl, voiceEnabled] = await Promise.all([
      invoke("control_targets").catch(() => []),
      invoke("cube_control_enabled").catch(() => false),
      invoke("voice_available").catch(() => false),
    ]);
    setControlTargets(targets);
    model.cubeControl = cubeControl;
    model.server = server;
    model.connected = true;
    voice.enabled = voiceEnabled;
    model.editing = false;
    fields.token.value = "";
    setStored("server", server);
    status("Connected");
    const preferred = getStored(originKey("selection"), null);
    const available = model.sessions.some((session) => session.id === preferred);
    if (!deviceChats?.get(model.selection)) {
      await select(available ? preferred : model.sessions.at(-1)?.id ?? null);
    }
    await pendingMutation();
  } catch (error) {
    notice(describe(error));
  } finally {
    model.connecting = false;
    render();
  }
}

async function discardVoice() {
  if (voice.stage === "idle" || voice.stage === "discarding") return;
  const version = ++voice.version;
  window.clearTimeout(voice.timer);
  window.clearTimeout(voice.preview);
  voice.text = "";
  voice.stage = "discarding";
  render();
  await invoke("voice_cancel").catch(() => {});
  if (version === voice.version) { voice.stage = "idle"; render(); }
}

async function previewVoice(version) {
  if (version !== voice.version || voice.stage !== "recording") return;
  try {
    const text = await invoke("voice_preview");
    if (version === voice.version && voice.stage === "recording" && text) {
      voice.text = text;
      renderVoice();
    }
  } catch {
    // Keep capturing. The final transcript can still succeed if a preview fails.
  }
  if (version === voice.version && voice.stage === "recording") {
    voice.preview = window.setTimeout(() => void previewVoice(version), 2000);
  }
}

function keepVoiceDraft(text) {
  fields.prompt.value = [fields.prompt.value.trimEnd(), text].filter(Boolean).join(" ");
}

async function finishVoice(send) {
  if (voice.stage !== "recording") return;
  const version = voice.version;
  window.clearTimeout(voice.timer);
  window.clearTimeout(voice.preview);
  voice.stage = "transcribing";
  render();
  let input = "";
  try {
    const text = await invoke("voice_finish");
    if (version !== voice.version) return;
    input = text.trim();
    if (!input) notice("No speech was detected.");
    else if (!send) {
      keepVoiceDraft(input);
      notice("Recording limit reached. Review and send the transcript when ready.");
    }
  } catch (error) {
    if (version !== voice.version) return;
    if (voice.text) {
      keepVoiceDraft(voice.text);
      notice("Final transcription failed. The partial transcript is in your draft.");
    } else notice(describe(error));
  } finally {
    if (version === voice.version) { voice.stage = "idle"; voice.text = ""; render(); }
  }
  if (version === voice.version && send && input) {
    // Preserve a typed draft and make a failed voice submission recoverable.
    await submitInput(input, true);
  }
}

async function recordVoice() {
  if (model.editing || !model.selection || model.sending || deviceChats?.get(model.selection)) return;
  if (!voice.enabled) {
    notice("Voice is unavailable on this server. Enable the local transcription service and reconnect.");
    return;
  }
  if (voice.stage === "recording") {
    await finishVoice(true);
    return;
  }
  if (voice.stage !== "idle") return;
  const version = ++voice.version;
  voice.stage = "starting";
  notice();
  render();
  try {
    await invoke("voice_start");
    if (version !== voice.version) return;
    voice.stage = "recording";
    voice.preview = window.setTimeout(() => void previewVoice(version), 1500);
    voice.timer = window.setTimeout(() => void finishVoice(false), 25_000);
  } catch (error) {
    if (version === voice.version) { voice.stage = "idle"; notice(describe(error)); }
  } finally { render(); }
}

async function pendingMutation(command, payload) {
  if (model.sending || !model.connected) return;
  const origin = model.server;
  const saved = pendingByOrigin.get(origin);
  const pending = saved || (command && { command, payload });
  if (!pending) return;
  pendingByOrigin.set(origin, pending);
  model.sending = true;
  render();
  try {
    const result = await invoke(pending.command, pending.payload);
    pendingByOrigin.delete(origin);
    notice(saved && command ? "The earlier request was recovered. Submit again to send this draft." : "");
    if (pending.command === "create_session") {
      if (!model.sessions.some((session) => session.id === result.id)) model.sessions.push(result);
      if (fields.title.value.trim() === pending.payload.title) fields.title.value = "";
      await select(result.id);
    } else {
      const run = pending.command === "submit_computer" ? result.run : result;
      if (pending.command === "submit_computer") model.controls.set(run.id, result.control);
      if (run.session_id !== model.selection) return;
      if (fields.prompt.value.trim() === pending.payload.input) fields.prompt.value = "";
      mergeRun(run);
      schedulePoll(0);
    }
    return pending === saved && command ? false : true;
  } catch (error) {
    if (!error?.retryable) pendingByOrigin.delete(origin);
    notice(error?.retryable ? describe(error) + " Reconnect or submit again to recover the pending request." : describe(error));
    return false;
  } finally {
    model.sending = false;
    render();
  }
}

async function submitInput(input, fromVoice = false) {
  if (!input || model.editing || model.sending || voice.stage !== "idle") return false;
  if (hasDeviceCredentials(input)) {
    fields.prompt.value = "";
    routeDeviceEnrollment(input);
    return true;
  }
  if (!model.selection) return false;
  const index = fields["control-target"].value;
  const target = index === "" || deviceChats?.get(model.selection) ? null : model.targets[Number(index)];
  if (!target && await deviceChats?.route(input)) return true;
  if (!model.connected) return false;
  const session = model.selection;
  const server = model.server;
  resetControlTarget();
  const payload = {input, session, key: newKey()};
  const command = target ? "submit_computer" : "submit";
  if (target) {
    payload.selection = {device_id: target.device_id, target_id: target.target_id};
    payload.proof = newKey() + newKey();
  }
  const sent = await pendingMutation(command, payload);
  if (fromVoice && !sent && model.selection === session && model.server === server &&
      pendingByOrigin.get(server)?.payload.key !== payload.key) keepVoiceDraft(input);
  return sent;
}

clearLegacyDrafts();
fields.server.value = getStored("server", "");
find("connect-form").addEventListener("submit", connect);
fields.refresh.addEventListener("click", () => { notice(); void refresh(); });
fields["show-sessions"].addEventListener("click", () => { model.sessionsOpen = !model.sessionsOpen; render(); });
fields["connection-button"].addEventListener("click", () => {
  void discardVoice();
  model.sessionsOpen = false;
  model.editing = !model.editing;
  render();
});
fields.disconnect.addEventListener("click", async () => {
  if (model.sending || model.connecting) return;
  try {
    await discardVoice();
    await invoke("disconnect");
    model.epoch++;
    model.connected = false;
    model.cubeControl = false;
    voice.enabled = false;
    model.sessions = [];
    if (deviceChats?.get(model.selection)) model.editing = false;
    else model.selection = null;
    model.runs = [];
    model.approvals.clear();
    model.decided.clear();
    model.controls.clear();
    setControlTargets([]);
    pendingByOrigin.clear();
    fields.title.value = "";
    fields.prompt.value = "";
    resetControlTarget();
    window.clearTimeout(model.timer);
    status("Offline");
    notice();
    render();
  } catch (error) {
    notice(describe(error));
  }
});
fields.record.addEventListener("click", () => { void recordVoice(); });
fields["discard-voice"].addEventListener("click", () => { void discardVoice(); });
fields.cube.addEventListener("click", () => { void invoke("cube_open").catch((error) => notice(describe(error))); });
void invoke("cube_available").then((available) => { fields.cube.hidden = !available; }).catch(() => {});
fields.sessions.addEventListener("click", (event) => {
  const id = event.target.closest("[data-session]")?.dataset.session;
  if (id) {
    model.sessionsOpen = false;
    notice();
    void select(id);
  }
});
find("new-session").addEventListener("submit", (event) => {
  event.preventDefault();
  const title = fields.title.value.trim() || "New chat";
  model.sessionsOpen = false;
  void pendingMutation("create_session", { title, key: newKey() });
});
fields.composer.addEventListener("submit", (event) => {
  event.preventDefault();
  void submitInput(fields.prompt.value.trim());
});
fields.prompt.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !event.isComposing) {
    event.preventDefault();
    fields.composer.requestSubmit();
  }
});
fields["control-target"].addEventListener("change", render);
fields.messages.addEventListener("click", async (event) => {
  if (deviceChats?.get(model.selection)) return void deviceChats.click(event);
  const stop = event.target.closest("[data-stop-control]")?.dataset.stopControl;
  if (stop && !model.stopping.has(stop)) {
    const epoch = model.epoch;
    model.stopping.add(stop);
    render();
    try {
      const control = await invoke("stop_control", { run: stop });
      if (epoch === model.epoch) {
        model.controls.set(stop, control);
        model.approvals.delete(stop);
      }
    } catch (error) {
      if (epoch === model.epoch) notice(describe(error));
    } finally {
      model.stopping.delete(stop);
      if (epoch === model.epoch) { render(); schedulePoll(0); }
    }
    return;
  }
  const review = event.target.closest("[data-approval]")?.dataset;
  if (review) {
    const { approval, runId, decision } = review;
    if (model.deciding.has(approval) || model.approvals.get(runId)?.id !== approval ||
        model.stopping.has(runId) || model.cancelling.has(runId) ||
        model.controls.get(runId)?.status === "stopped") return;
    const action = model.approvals.get(runId).action;
    const confirmDestructive = decision === "approve" && action.kind === "shell_command" &&
      action.destructive && Boolean(event.target.closest(".approval").querySelector("[data-destructive-confirmation]")?.checked);
    if (decision === "approve" && action.destructive && !confirmDestructive) return;
    const epoch = model.epoch;
    model.deciding.add(approval);
    render();
    try {
      if (decision === "approve" && action.kind === "client_file_create") {
        await invoke("save_local_file", { run: runId, approval, reviewed: action.file });
      } else {
        await invoke("decide_approval", { run: runId, approval, decision: decision === "move" ? "deny" : decision, confirmDestructive: Boolean(confirmDestructive) });
        if (decision === "move" && epoch === model.epoch) await deviceChats.transfer(action);
      }
      if (epoch === model.epoch) {
        model.decided.add(approval);
        if (decision === "approve" && action.kind === "ble_device_credentials") {
          document.dispatchEvent(new CustomEvent("adlamrub:device-credentials", { detail: action.device_id }));
        }
      }
    } catch (error) {
      if (epoch === model.epoch) notice(describe(error));
    } finally {
      model.deciding.delete(approval);
      if (epoch === model.epoch) { render(); schedulePoll(0); }
    }
    return;
  }
  const id = event.target.closest("[data-cancel]")?.dataset.cancel;
  if (!id || model.cancelling.has(id)) return;
  const epoch = model.epoch;
  model.cancelling.add(id);
  render();
  try {
    const run = await invoke("cancel", { id });
    if (epoch === model.epoch) mergeRun(run);
  } catch (error) {
    notice(describe(error));
  } finally {
    model.cancelling.delete(id);
    render();
    schedulePoll(0);
  }
});
window.addEventListener("online", () => { if (model.connected) void refresh(); });
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible" && model.connected) void refresh();
  if (document.visibilityState === "hidden") void discardVoice();
});
