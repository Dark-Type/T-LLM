(async () => {
  if (window.adlamrubSmokeRunning) return;
  window.adlamrubSmokeRunning = true;
  const invoke = (...args) => window.__TAURI_INTERNALS__.invoke(...args);
  const find = (id) => document.getElementById(id);
  const errors = [];
  window.addEventListener("error", (event) => errors.push(event.message || event.target?.src || "Asset load error"), true);
  const wait = async (predicate, action, timeout = 20000) => {
    const end = Date.now() + timeout;
    while (Date.now() < end) {
      const value = predicate();
      if (value) return value;
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    throw new Error(action + " · " + find("connection-status")?.textContent + " · " + find("notice")?.textContent + " · " + errors.join("; "));
  };
  const connect = async () => {
    find("server").value = "http://127.0.0.1:18765";
    find("token").value = "fixture-owner-token-at-least-32-characters";
    find("connect").click();
    await wait(() => find("connection-status").textContent === "Connected", "Connect");
  };
  const run = (input, status) => [...document.querySelectorAll("[data-run]")].find(
    (item) => item.dataset.status === status && item.querySelector(".user-message").textContent === input
  );
  const session = (title) => [...document.querySelectorAll("[data-session]")].find(
    (item) => item.textContent === title
  );
  try {
    await wait(() => document.readyState === "complete" && find("connect") && window.__TAURI_INTERNALS__?.invoke, "Load the main window");
    if (document.querySelector("h1").textContent !== "adlamrub") throw new Error("Show the project title");
    await connect();
    (await wait(() => session("Shared handoff"), "Discover the Telegram session")).click();
    await wait(() => {
      const microphone = find("record").getBoundingClientRect();
      return microphone.height > 0 && microphone.bottom <= window.innerHeight;
    }, "Keep the voice control visible even with transcription disabled");
    find("record").click();
    if (!find("notice").textContent.includes("Voice is unavailable")) throw new Error("Explain unavailable voice input");
    if (find("composer").querySelector('input[type="checkbox"]')) throw new Error("Tools are proposed in chat");
    const original = await wait(() => run("Remember Cedar Observatory.", "succeeded"), "Read Telegram run");
    if (!original.textContent.includes("telegram")) throw new Error("Render the Telegram channel");
    await wait(() => run("Recall from the CLI.", "succeeded"), "Read CLI turn");

    find("title").value = "GUI scratch session";
    find("create").click();
    await wait(() => session("GUI scratch session")?.getAttribute("aria-current") === "true", "Create and select a session");
    session("Shared handoff").click();
    await wait(() => run("Remember Cedar Observatory.", "succeeded"), "Reselect shared session");

    find("prompt").value = "Recall from the GUI.";
    find("send").click();
    const answer = await wait(() => run("Recall from the GUI.", "succeeded"), "Poll GUI answer");
    if (!answer.textContent.includes("Cedar Observatory")) throw new Error("Recall shared context");

    const staged = "Hold this run for cancellation.";
    find("prompt").value = staged;
    find("send").click();
    const pending = await wait(() => run(staged, "running"), "Observe the running state");
    pending.querySelector("[data-cancel]").click();
    await wait(() => run(staged, "cancelled"), "Poll cancellation");

    session("GUI scratch session").click();
    await wait(() => session("GUI scratch session").getAttribute("aria-current") === "true", "Open approval fixture session");
    find("prompt").value = "Search for the course fixture.";
    find("send").click();
    const search = await wait(() => document.querySelector(".approval"), "Review model-selected web search");
    const searchAction = JSON.parse(search.querySelector("pre").textContent);
    if (searchAction.kind !== "tool_use" || searchAction.arguments.query !== "course fixture") {
      throw new Error("Show the exact proposed search");
    }
    search.querySelector('[data-decision="deny"]').click();
    await wait(() => run("Search for the course fixture.", "succeeded")?.textContent.includes("Search denied."), "Deny search without sending the query");
    const localFile = "Create a console program in Rust that asks for my name and then greets me. Save it to your desktop.";
    find("prompt").value = localFile;
    find("send").click();
    const fileReview = await wait(() => document.querySelector(".approval"), "Review the exact local file");
    const fileAction = JSON.parse(fileReview.querySelector("pre").textContent);
    if (fileAction.kind !== "client_file_create" || fileAction.file.name !== "greet.rs" ||
        !fileAction.file.text.includes('println!("Hello, {}!", name.trim());')) {
      throw new Error("Show the destination and contents of the local file");
    }
    const supportsFile = await invoke("local_file_supported");
    const fileButton = fileReview.querySelector(supportsFile ? '[data-decision="approve"]' : '[data-decision="deny"]');
    if (supportsFile && fileButton.textContent !== "Save once") throw new Error("Offer an exact one-time save");
    if (!supportsFile && fileReview.querySelector('[data-decision="approve"]')) throw new Error("Require the desktop app");
    fileButton.click();
    const fileOutcome = supportsFile ? "Local file saved." : "Local file save denied.";
    await wait(() => run(localFile, "succeeded")?.textContent.includes(fileOutcome), "Wait for the local file outcome");
    const reminderPrompt = "Remind me to check the course fixture in ten minutes.";
    find("prompt").value = reminderPrompt;
    find("send").click();
    const review = await wait(() => document.querySelector(".approval"), "Review the reminder before deciding");
    const action = JSON.parse(review.querySelector("pre").textContent);
    if (action.telegram_chat_id !== "501" || !action.message.endsWith("Review fixture")) throw new Error("Show the exact reminder and recipient");
    review.querySelector('[data-decision="deny"]').click();
    await wait(() => run(reminderPrompt, "succeeded")?.textContent.includes("Reminder denied."), "Deny the reminder");
    const computerPrompt = "Enter the practice note using computer control.";
    await wait(() => !find("control-picker").hidden && find("control-target").options.length === 2, "Discover the simulated window");
    find("control-target").selectedIndex = 1;
    find("control-target").dispatchEvent(new Event("change"));
    find("prompt").value = computerPrompt;
    find("send").click();
    const computerReview = await wait(() => document.querySelector(".approval"), "Review the exact computer input");
    const input = JSON.parse(computerReview.querySelector("pre").textContent);
    if (input.window !== "Practice form" || input.element !== "Note" || !input.simulated || input.input.text !== "The fixture note was typed.") {
      throw new Error("Show the selected fixture window, field, and exact input");
    }
    if (!run(computerPrompt, "running").querySelector("[data-stop-control]")) throw new Error("Show the control stop action");
    computerReview.querySelector('[data-decision="approve"]').click();
    await wait(() => run(computerPrompt, "succeeded")?.textContent.includes("One computer input was applied."), "Approve one fixture input");
    session("Shared handoff").click();
    await wait(() => run(staged, "cancelled"), "Restore the handoff session");

    find("connection-button").click();
    find("disconnect").click();
    await wait(() => find("connection-status").textContent === "Offline", "Disconnect");
    const nativeCore = window.__TAURI__.core;
    window.__TAURI__.core = {
      ...nativeCore,
      invoke(name, args) {
        if (name === "voice_available") return Promise.resolve(true);
        if (name === "voice_start" || name === "voice_cancel") return Promise.resolve();
        if (name === "voice_preview") return Promise.resolve("Tell me the current");
        if (name === "voice_finish") return Promise.resolve("Tell me the current time.");
        return nativeCore.invoke(name, args);
      },
    };
    await connect();
    await wait(() => run(staged, "cancelled") && run("Recall from the GUI.", "succeeded"), "Recover selected session and history");
    find("record").click();
    await wait(() => find("transcript").textContent === "Tell me the current", "Show word spacing in the live transcript");
    if (run("Tell me the current time.", "succeeded")) throw new Error("Do not submit the live preview");
    find("discard-voice").click();
    await wait(() => find("voice-preview").hidden, "Discard a live transcript");
    if (find("prompt").value || run("Tell me the current time.", "succeeded")) throw new Error("Discard keeps audio out of the chat");
    find("record").click();
    await wait(() => find("transcript").textContent === "Tell me the current", "Record again after discard");
    find("record").click();
    await wait(() => run("Tell me the current time.", "succeeded"), "Send the final transcript with word spacing");
    window.__TAURI__.core = nativeCore;
    find("prompt").value = "Turn the lights on.";
    find("send").click();
    await wait(() => session("IoT · Shared handoff")?.getAttribute("aria-current") === "true", "Open a separate Wi-Fi IoT chat");
    const light = await wait(() => document.querySelector(".approval"), "Review the exact Wi-Fi light");
    if (!light.textContent.includes("light.fixture_only")) throw new Error("Show the configured light");
    light.querySelector('[data-decision="deny"]').click();
    await wait(() => run("Turn the configured light on.", "succeeded")?.textContent.includes("Wi-Fi action denied."), "Deny the Wi-Fi action");
    find("prompt").value = "Do it again.";
    find("send").click();
    const secondLight = await wait(() => document.querySelector(".approval"), "Review the repeated Wi-Fi action");
    secondLight.querySelector('[data-decision="approve"]').click();
    await wait(() => [...document.querySelectorAll(".reply-body")].some((reply) =>
      reply.textContent === "Wi-Fi bridge accepted the action."), "Verify the approved call reached the Wi-Fi bridge");
    if (await invoke("device_management_supported")) {
      session("GUI scratch session").click();
      await wait(() => session("GUI scratch session")?.getAttribute("aria-current") === "true", "Open the local-file fixture chat");
      const home = "Create an empty file named home-save-fixture.txt in my home folder.";
      find("prompt").value = home;
      find("send").click();
      const homeCard = await wait(() => document.querySelector(".approval"), "Review a save to the home folder");
      if (!homeCard.textContent.includes("Home folder (~)")) throw new Error("Label the exact home folder alias");
      homeCard.querySelector('[data-decision="approve"]').click();
      await wait(() => run(home, "succeeded")?.textContent.includes("Home file saved."), "Save under the fixture HOME");
      find("title").value = "GUI CubeTouch benchmark";
      find("create").click();
      await wait(() => session("GUI CubeTouch benchmark")?.getAttribute("aria-current") === "true", "Open the CubeTouch benchmark chat");
      const request = 'Press ClickerFlicker once.';
      find("prompt").value = `I have this device, with these creds
mac: "02:00:00:00:00:01", uuid: "fixture-uuid0001", localKey: "fixture-key-0001",
deviceId: "fixture-device01", category: "kg", productId: "fixture1", deviceName: "Fingerbot".
Call it "ClickerFlicker" and activate it as soon as you will be able to connect it.`;
      find("send").click();
      await wait(() => find("devices").open && find("device-name").value === "ClickerFlicker", "Review the private chat enrollment");
      if (find("prompt").value || find("device-paste").type !== "password" ||
          JSON.parse(find("device-paste").value).localKey !== "fixture-key-0001") {
        throw new Error("Send credentials only to the private enrollment form");
      }
      find("device-save").click();
      const pressReview = async () => {
        const card = await wait(() => !find("devices").open && document.querySelector("[data-device-approval]"),
          "Review one CubeTouch press", 150000);
        if (!card.textContent.includes("Press ClickerFlicker once.")) throw new Error("Show the exact registered CubeTouch");
        return card;
      };
      (await pressReview()).querySelector('[data-device-review="deny"]').click();
      await wait(() => run(request, "cancelled")?.textContent.includes("Device action denied."), "Deny the CubeTouch press");
      if (find("connection-status").textContent !== "On this device") throw new Error("Show that the device chat stays local");
      const deviceChat = find("sessions").querySelector('[aria-current="true"]').dataset.session;
      session("GUI CubeTouch benchmark").click();
      await wait(() => session("GUI CubeTouch benchmark")?.getAttribute("aria-current") === "true", "Return to the original chat");
      if (run(request, "cancelled")) throw new Error("Keep Bluetooth history out of the original chat");
      find("sessions").querySelector('[data-session="' + deviceChat + '"]').click();
      find("connection-button").click();
      find("disconnect").click();
      await wait(() => find("connect").textContent === "Connect" && !find("composer").hidden, "Keep the private chat open offline");
      find("prompt").value = "Please do not press it.";
      find("send").click();
      await wait(() => find("notice").textContent.includes("The local model did not propose an action"),
        "Respect a negated device request", 150000);
      find("prompt").value = "Could you give it one quick tap?";
      find("send").click();
      const press = (await pressReview()).querySelector('[data-device-review="approve"]');
      if (press.textContent !== "Press once") throw new Error("Offer one exact CubeTouch press");
      press.click();
      await wait(() => run(request, "succeeded")?.textContent.includes("ClickerFlicker acknowledged the action."), "Receive the local companion result");
      for (const [message, check] of [
        ["Bluetooth companion stopped unexpectedly", "Report a stopped companion without crashing the app"],
        ["acknowledged the press but did not report the trigger change", "Distinguish an acknowledgement from verified trigger state"],
      ]) {
        find("prompt").value = "Do it again.";
        find("send").click();
        (await pressReview()).querySelector('[data-device-review="approve"]').click();
        await wait(() => [...document.querySelectorAll('[data-status="failed"]')]
          .some((item) => item.textContent.includes(message)), check);
      }
    }
    await invoke("smoke_result", { report: "ok" });
  } catch (error) {
    await invoke("smoke_result", { report: String(error) });
  }
})();
