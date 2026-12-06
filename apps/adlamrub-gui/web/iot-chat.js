(() => {
  const chats = getStored("device-chats", []);
  const wifiPrefix = "IoT · ";
  const repeat = /^(?:please\s+)?(?:again|(?:do|play) (?:it|that) again|repeat(?: it| that| the (?:last )?action)?|(?:press|activate|trigger) it again)[.!?]*$/i;
  let pending = null;
  let choosing = false;
  let registered = [];

  function save() {
    setStored("device-chats", chats);
  }

  function get(id) {
    return chats.find((chat) => chat.id === id);
  }

  function source() {
    return model.server + "#" + model.selection;
  }

  function openLocal() {
    const current = get(model.selection);
    if (current) return current;
    const key = source();
    let chat = chats.find((item) => item.source === key);
    if (!chat) {
      chat = {id: "device:" + newKey(), source: key, title: "Device chat · Local", turns: []};
      chats.push(chat);
      save();
    }
    void select(chat.id);
    return chat;
  }

  function remember(chat, device) {
    chat.device = device;
    chat.title = device.name + " · Local";
    save();
  }

  function titleFor(action, device) {
    return action === "press" ? "Press " + device.name + " once." :
      (action === "lock" ? "Lock " : "Unlock ") + device.name + ".";
  }

  function append(chat, input, output, status = "succeeded") {
    chat.turns.push({id: newKey(), input, output, status, channel: "desktop"});
    chat.turns = chat.turns.slice(-40);
    save();
  }

  async function propose(chat, input) {
    if (pending) {
      notice("Finish the open device approval first.");
      return;
    }
    notice("Waiting for the local device model…");
    try {
      const review = await invoke("propose_local_device_action", {
        input, previousDevice: chat.device?.id, previousAction: chat.action,
      });
      remember(chat, review.device);
      chat.action = review.action;
      save();
      notice();
      pending = {chat, review, busy: false};
      window.setTimeout(() => {
        if (pending?.review.id !== review.id || pending.busy) return;
        append(chat, titleFor(review.action, review.device), "Approval expired.", "cancelled");
        pending = null;
        render();
      }, Math.max(0, review.expires_at_ms - Date.now()) + 100);
    } catch (error) {
      notice(describe(error));
    }
    render();
  }

  async function click(event) {
    const decision = event.target.closest("[data-device-review]")?.dataset.deviceReview;
    if (!decision || !pending || pending.busy || pending.chat.id !== model.selection) return;
    const {chat, review} = pending;
    pending.busy = true;
    render();
    try {
      const accepted = await invoke("review_local_device_action", {id: review.id, approve: decision === "approve"});
      const result = decision === "deny" ? "Device action denied." :
        accepted ? review.device.name + " acknowledged the action." : "The device did not confirm the action. Check it before trying again.";
      append(chat, titleFor(review.action, review.device), result, decision === "deny" ? "cancelled" : accepted ? "succeeded" : "failed");
    } catch (error) {
      append(chat, titleFor(review.action, review.device), describe(error), "failed");
    } finally {
      pending = null;
      render();
    }
  }

  function renderChat(chat, timeline) {
    if (!chat.turns.length && pending?.chat !== chat) {
      const welcome = node("section", undefined, "welcome");
      welcome.append(node("h3", "Device chat"), node("p",
        "Bluetooth requests stay on this device. Ask for a registered device by name or paste its credentials to open local setup.", "muted"));
      timeline.append(welcome);
    }
    for (const turn of chat.turns) timeline.append(renderRun(turn));
    if (pending?.chat !== chat) return;
    const {review, busy} = pending;
    const card = node("section", undefined, "approval");
    card.dataset.deviceApproval = review.id;
    card.append(node("h3", titleFor(review.action, review.device)), node("p", "Bluetooth on this device"));
    const actions = node("div", undefined, "approval-actions");
    const label = review.action === "press" ? "Press once" : review.action === "lock" ? "Lock once" : "Unlock once";
    for (const [value, text] of [["approve", label], ["deny", "Deny"]]) {
      const button = node("button", text, value === "approve" ? "primary" : "cancel");
      button.type = "button";
      button.dataset.deviceReview = value;
      button.disabled = busy;
      actions.append(button);
    }
    card.append(actions);
    timeline.append(card);
  }

  function matchesName(input, name) {
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return Boolean(escaped) && new RegExp("(^|[^\\p{L}\\p{N}])" + escaped + "($|[^\\p{L}\\p{N}])", "iu").test(input);
  }

  function wifiAction(input) {
    if (/\b(?:turn|switch|set)\b/i.test(input) && /\b(?:lights?|lamps?)\b/i.test(input)) {
      const states = input.match(/\b(?:on|off)\b/gi);
      if (states?.length === 1) return {scope: "lights", input: "Turn the configured light " + states[0].toLowerCase() + "."};
    }
    if (model.cubeControl && /\b(?:press|activate|trigger|click)\b/i.test(input) && /\bcube[ -]?touch\b/i.test(input)) {
      return {scope: "cubetouch", input: "Press the Wi-Fi CubeTouch once."};
    }
    return null;
  }

  function wifiSession() {
    return model.sessions.find((session) => session.id === model.selection && session.title.startsWith(wifiPrefix));
  }

  function requiresTransfer(action) {
    return ["client_cube_touch_press", "ble_device_action", "ble_device_rename", "ble_device_credentials"].includes(action.kind) ||
      (["cube_touch_press", "light_set"].includes(action.kind) && !wifiSession());
  }

  async function transfer(action) {
    if (action.kind === "light_set") {
      return sendWifi({scope: "lights", input: "Turn the configured light " + action.state + "."});
    }
    if (action.kind === "cube_touch_press") {
      return sendWifi({scope: "cubetouch", input: "Press the Wi-Fi CubeTouch once."});
    }
    const chat = openLocal();
    const known = model.deviceManagementSupported ? await invoke("local_devices").catch(() => []) : [];
    const device = known.find((entry) => entry.id === action.device?.id || entry.name === action.device_name);
    if (!device) {
      notice("Open Devices on the Bluetooth client to review this registration.");
    } else if (action.kind === "ble_device_credentials" || action.kind === "ble_device_rename") {
      document.dispatchEvent(new CustomEvent("adlamrub:device-credentials", {detail: device.id}));
    } else {
      await propose(chat, titleFor(action.action || "press", device));
    }
  }

  async function sendWifi(command) {
    fields.prompt.value = "";
    if (!model.connected) {
      notice("Connect to the server to use Wi-Fi devices.");
      return;
    }
    resetControlTarget();
    if (!wifiSession()) {
      const previous = model.sessions.find((session) => session.id === model.selection);
      const key = originKey("iot-chat." + model.selection);
      const existing = getStored(key, null);
      if (model.sessions.some((session) => session.id === existing)) {
        await select(existing);
      } else {
        const created = await pendingMutation("create_session", {
          title: (wifiPrefix + (previous?.title ?? "Wi-Fi devices")).slice(0, 100),
          key: newKey(),
        });
        if (!created || !wifiSession()) return;
        setStored(key, model.selection);
      }
    }
    await pendingMutation("submit", {input: command.input, toolAccess: command.scope, session: model.selection, key: newKey()});
  }

  async function route(input) {
    if (choosing) return true;
    choosing = true;
    const selection = model.selection;
    try {
      const local = get(selection);
      const again = repeat.test(input);
      const previous = !local && again ? model.runs.at(-1)?.input : null;
      const target = previous && /\b(?:press|activate|trigger|click|lock|unlock)\b/i.test(previous) ? previous : input;
      const press = /\b(?:press|activate|trigger|click)\b/i.test(target);
      const unlock = /\bunlock\b/i.test(target);
      const lock = /\block\b/i.test(target) && !unlock;
      const bluetooth = /\b(?:bluetooth|ble|fingerbot|cube[ -]?touch)\b/i.test(target);
      const wantsWifi = /\b(?:wi-?fi|home assistant)\b/i.test(input);
      let wifi = wifiAction(input);
      if (again && wifiSession()) {
        wifi = [...model.runs].reverse().map((run) => wifiAction(run.input)).find(Boolean);
      }
      let devices = wantsWifi ? [] : registered;
      if (!wantsWifi && model.deviceManagementSupported && (press || lock || unlock || bluetooth || local)) {
        devices = await invoke("local_devices").catch(() => registered);
        registered = devices;
      }
      if (selection !== model.selection) return true;
      const matching = devices.filter((device) => matchesName(target, device.name));
      if (!local && !wifi && !(bluetooth && (press || lock || unlock)) && !matching.length && !wifiSession()) return false;
      if (wifi && (wantsWifi || (!matching.length && !(local?.device && again)))) {
        if (/\b(?:don't|do not|never|without)\b/i.test(input)) {
          notice("No device action was requested.");
          return true;
        }
        await sendWifi(wifi);
        return true;
      }
      if (wifiSession() && !local && !matching.length && !bluetooth) {
        notice("Use a regular chat for requests outside Wi-Fi device control.");
        return true;
      }
      fields.prompt.value = "";
      const chat = local || openLocal();
      if (model.deviceManagementSupported) {
        await propose(chat, previous && target !== input && matching.length ? previous : input);
      } else {
        notice("Local Bluetooth is unavailable in this build. Use a client with the Bluetooth companion or ask for a configured Wi-Fi device.");
      }
      return true;
    } finally {
      choosing = false;
    }
  }

  deviceChats = {
    all: () => chats, get, route, click, render: renderChat, openLocal, requiresTransfer, transfer,
    updateDevices(devices) { registered = devices; },
    enrolled(chat, device, press) {
      remember(chat, device);
      append(chat, "Register " + device.name + ".", "Verified over Bluetooth and saved on this device.");
      if (press && device.kind === "cubetouch") void propose(chat, titleFor("press", device));
      render();
    },
  };
  find("new-device-chat").addEventListener("click", () => {
    const chat = {id: "device:" + newKey(), title: "Device chat · Local", turns: []};
    chats.push(chat);
    save();
    notice();
    void select(chat.id);
  });
  render();
})();
