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

  function resetForm() {
    replace = null;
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

  async function loadDevices() {
    const devices = await invoke("local_devices");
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

  async function openEditor(id) {
    if (busy || dialog.open || open.hidden) return;
    await discardVoice();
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
      save.disabled = false;
    } catch (error) {
      list.replaceChildren();
      status.textContent = describe(error);
    }
  }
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
    paste.value = "";
    busy = true;
    save.disabled = true;
    reset.disabled = true;
    status.textContent = request.paste ? "Verifying the device over Bluetooth…" : "Saving the device name…";
    try {
      const device = await invoke("save_local_device", request);
      resetForm();
      await loadDevices();
      status.textContent = "Saved " + device.name + ". You can use that name in chat.";
    } catch (error) {
      status.textContent = describe(error);
    } finally {
      busy = false;
      save.disabled = false;
      reset.disabled = false;
    }
  });

  void invoke("device_management_supported").then((supported) => { open.hidden = !supported; }).catch(() => {});
})();
