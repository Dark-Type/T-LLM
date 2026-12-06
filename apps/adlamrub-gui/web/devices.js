(() => {
  const dialog = find("devices");
  const open = find("devices-button");
  const name = find("device-name");
  const paste = find("device-paste");
  const list = find("device-list");
  const status = find("devices-status");
  const save = find("device-save");
  const reset = find("device-add-new");
  let replace = null;
  let busy = false;
  let enrollment = null;

  function resetForm() {
    replace = null;
    enrollment = null;
    name.value = "";
    paste.value = "";
    paste.required = true;
    find("device-hint").textContent = "Keep the device nearby while Adlamrub verifies it and saves its credentials to this Mac’s Keychain.";
    reset.hidden = true;
    save.textContent = "Verify and save";
  }

  function edit(device) {
    replace = device.id;
    name.value = device.name;
    paste.value = "";
    paste.required = false;
    find("device-hint").textContent = "Leave credentials blank to rename only. Paste replacements here to verify and save them to this Mac’s Keychain.";
    reset.hidden = false;
    save.textContent = "Save changes";
    status.textContent = "";
  }

  function parseEnrollment(input) {
    const fields = ["mac", "uuid", "localKey", "deviceId", "category", "productId", "deviceName"];
    const pattern = new RegExp(
      '\\b(' + [...fields, "peripheralId"].join("|") + ')["\\x27]?\\s*:\\s*("(?:[^"\\\\]|\\\\.)*")',
      "gi",
    );
    const data = Object.create(null);
    let invalid = false;
    const intent = input.replace(pattern, (_, rawKey, literal) => {
      const key = [...fields, "peripheralId"].find((field) => field.toLowerCase() === rawKey.toLowerCase());
      try {
        if (key in data) invalid = true;
        // A copied Markdown credential block may escape its literal backtick.
        data[key] = JSON.parse(literal.replaceAll("\\" + String.fromCharCode(96), String.fromCharCode(96)));
      } catch {
        invalid = true;
      }
      return " ";
    });
    if (invalid || fields.some((key) => !data[key])) return null;
    const named = intent.match(
      /\b(?:call it|name it|register it as|add it as)\s+(?:"([^"\r\n]{1,64})"|“([^”\r\n]{1,64})”|'([^'\r\n]{1,64})'|([\p{L}\p{N}_-]{1,64}))/iu,
    );
    const press = data.category.toLowerCase() === "kg" && /\b(?:activate|press|trigger)\s+(?:it|the device|its button)\b/i.test(intent)
      && !/\b(?:do not|don't|never|without)\s+(?:activate|press|trigger|activating|pressing|triggering)\b/i.test(intent);
    return {
      name: named?.slice(1).find(Boolean)?.trim() ?? "",
      credentials: JSON.stringify(data),
      press,
    };
  }

  async function loadDevices() {
    const devices = await invoke("local_devices");
    deviceChats.updateDevices(devices);
    const rows = devices.map((device) => {
      const row = node("li", undefined, "device-row");
      const description = node("div");
      description.append(node("strong", device.name), node("small", device.kind === "lock" ? "Bluetooth lock" : "CubeTouch"));
      const button = node("button", "Edit", "quiet");
      button.type = "button";
      button.addEventListener("click", () => {
        if (busy) return;
        edit(device);
        name.focus();
      });
      row.append(description, button);
      return row;
    });
    list.replaceChildren(...rows);
    return devices;
  }

  async function openEditor(id, proposed = null) {
    if (busy || dialog.open || open.hidden) return;
    await discardVoice();
    if (busy || dialog.open) return;
    resetForm();
    status.textContent = "";
    save.disabled = true;
    dialog.showModal();
    try {
      const devices = await loadDevices();
      if (id) {
        const target = devices.find((device) => device.id === id);
        if (!target) {
          status.textContent = "That registration changed. Choose a device to continue.";
          save.disabled = false;
          return;
        }
        edit(target);
        paste.focus();
      }
      if (proposed) {
        const existing = devices.find((device) => device.name.toLowerCase() === proposed.name.toLowerCase());
        if (existing) edit(existing);
        enrollment = proposed;
        name.value = proposed.name;
        paste.value = proposed.credentials;
        proposed.credentials = "";
        find("device-hint").textContent = proposed.press
          ? "Verify this CubeTouch and save its credentials on this Mac. The chat will then ask you to approve one press."
          : "Verify this device and save its credentials on this Mac.";
        if (!name.value) name.focus();
      }
      save.disabled = false;
    } catch (error) {
      list.replaceChildren();
      status.textContent = describe(error);
    }
  }
  routeDeviceEnrollment = (input) => {
    if (!model.deviceManagementSupported) {
      notice("Enter these credentials in the Adlamrub chat or Devices editor on the Mac with the Bluetooth companion.");
      return;
    }
    if (dialog.open || busy) {
      notice("Finish the current local device review first.");
      return;
    }
    const proposed = parseEnrollment(input);
    if (!proposed) {
      notice("Couldn't read the credential block. Paste the complete block into the local Devices editor.");
      void openEditor();
      return;
    }
    proposed.chat = deviceChats.openLocal();
    void openEditor(null, proposed);
  };
  open.addEventListener("click", () => void openEditor());
  document.addEventListener("adlamrub:device-credentials", (event) => void openEditor(event.detail));
  find("devices-close").addEventListener("click", () => dialog.close());
  dialog.addEventListener("close", resetForm);
  reset.addEventListener("click", () => {
    resetForm();
    status.textContent = "";
    name.focus();
  });

  find("device-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    if (busy) return;
    const request = {name: name.value.trim(), paste: paste.value, replace};
    const followup = enrollment;
    paste.value = "";
    busy = true;
    save.disabled = true;
    reset.disabled = true;
    status.textContent = request.paste ? "Verifying the device over Bluetooth…" : "Saving the device name…";
    try {
      const device = await invoke("save_local_device", request);
      resetForm();
      await loadDevices().catch(() => {});
      status.textContent = "Saved " + device.name + ". You can use that name in chat.";
      if (followup) {
        dialog.close();
        deviceChats.enrolled(followup.chat, device, followup.press);
      }
    } catch (error) {
      status.textContent = describe(error);
    } finally {
      busy = false;
      save.disabled = false;
      reset.disabled = false;
    }
  });

  void invoke("device_management_supported").then((supported) => {
    model.deviceManagementSupported = supported;
    open.hidden = !supported;
    if (supported) void loadDevices().catch(() => {});
    render();
  }).catch(() => {});
})();
