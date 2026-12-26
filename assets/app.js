"use strict";

// Safari holds unsent data in memory, so only this much may be on its way.
const CHUNK = 512 * 1024;
const WINDOW = 4 * 1024 * 1024;
const RETRY_MS = [500, 1000, 2000, 4000];

const $ = (id) => document.getElementById(id);

const memory = {
  get: () => { try { return sessionStorage.getItem("session"); } catch { return null; } },
  set: (value) => { try { sessionStorage.setItem("session", value); } catch { /* not kept */ } },
  clear: () => { try { sessionStorage.removeItem("session"); } catch { /* not kept */ } },
};

let pairCode = new URLSearchParams(location.hash.slice(1)).get("pair");
let session = memory.get();
// The code works once, so don't leave it in the address bar or in history.
history.replaceState(null, "", location.pathname);

let socket = null;
let attempts = 0;
let retryTimer = 0;
let ended = false;
let run = 0; // Changes whenever the current sending loop must stop.
let transfer = null; // { files, received, saved, accepted }
let outcome = null; // How the last transfer ended.
let wake = () => {};

// ---- What the person sees ----

function say(title, detail = "", bad = false) {
  $("title").textContent = title;
  $("detail").textContent = detail;
  $("notice").classList.toggle("bad", bad);
}

function buttons({ choose = "", cancel = false }) {
  $("choose").hidden = !choose;
  $("choose").textContent = choose;
  $("cancel").hidden = !cancel;
}

function bytes(count) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let unit = 0;
  while (count >= 1000 && unit < units.length - 1) { count /= 1000; unit += 1; }
  return `${count.toFixed(unit > 1 && count < 100 ? 1 : 0)} ${units[unit]}`;
}

function listFiles() {
  $("files").replaceChildren(...transfer.files.map((file) => {
    const row = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = file.name;
    const state = document.createElement("span");
    state.className = "state";
    row.append(name, state);
    return row;
  }));
  transfer.files.forEach((_, index) => showFile(index));
}

function showFile(index) {
  const state = $("files").children[index].lastElementChild;
  const { files, received, saved } = transfer;
  state.classList.toggle("saved", saved[index]);
  if (saved[index]) state.textContent = "Saved";
  else if (received[index] > 0) state.textContent = `${Math.floor(100 * received[index] / files[index].size)}%`;
  else state.textContent = bytes(files[index].size);
}

function showOverall() {
  const total = transfer.files.reduce((sum, file) => sum + file.size, 0);
  const done = transfer.received.reduce((sum, count) => sum + count, 0);
  $("overall").hidden = false;
  $("overall-fill").style.transform = `scaleX(${total ? done / total : 1})`;
  $("overall-text").textContent = `${bytes(done)} of ${bytes(total)}`;
}

function link(label, className, address) {
  const anchor = document.createElement("a");
  anchor.className = className;
  anchor.textContent = label;
  anchor.href = address;
  return anchor;
}

function showShared(files) {
  $("shared").hidden = !files.length;
  $("photo-hint").hidden = !files.some((file) => file.image);
  $("shared-files").replaceChildren(...files.map((file) => {
    const row = document.createElement("li");
    const about = document.createElement("div");
    about.className = "about";
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = file.name;
    const state = document.createElement("span");
    state.className = "state";
    state.classList.toggle("saved", file.sent);
    state.textContent = file.sent ? "Sent" : bytes(file.size);
    about.append(name, state);

    const actions = document.createElement("div");
    actions.className = "actions";
    const address = `${file.key}/${encodeURIComponent(file.name)}`;
    if (file.image) {
      const view = link("View", "view", `/view/${address}`);
      // Leaving this page would close the connection to the PC.
      view.target = "_blank";
      view.rel = "noopener";
      actions.append(view);
    }
    const save = link("Save", "save", `/get/${address}`);
    save.download = file.name;
    actions.append(save);
    row.append(about, actions);
    return row;
  }));
}

function showReady() {
  say("Send to your PC", "Pick photos, videos or any other files.");
  buttons({ choose: "Choose files" });
}

function showWaiting() {
  say("Accept on your PC", "The PC is asking whether to receive these files.");
  buttons({ cancel: true });
}

function showSending() {
  const count = transfer.files.length;
  say(count === 1 ? "Sending 1 file" : `Sending ${count} files`, "Keep this page open and your screen on.");
  buttons({ cancel: true });
  showOverall();
}

function finish(title, detail, bad = false) {
  run += 1;
  wake();
  transfer = null;
  outcome = [title, detail, bad];
  showOutcome();
}

function showOutcome() {
  $("overall").hidden = true;
  say(...outcome);
  buttons({ choose: outcome[2] ? "Choose files" : "Send more files" });
}

function scanAgain(title) {
  ended = true;
  run += 1;
  memory.clear();
  $("peer").textContent = "Not connected";
  $("overall").hidden = true;
  $("files").replaceChildren();
  showShared([]);
  say(title, "Open your Camera and scan the QR code on your PC again.", true);
  buttons({});
}

// ---- Talking to the PC ----

const tell = (message) => socket.send(JSON.stringify(message));

function device() {
  const agent = navigator.userAgent;
  if (/iPhone/.test(agent)) return "iPhone";
  if (/iPad/.test(agent) || (/Macintosh/.test(agent) && navigator.maxTouchPoints > 1)) return "iPad";
  if (/Android/.test(agent)) return "Android phone";
  return "Browser";
}

function connect() {
  clearTimeout(retryTimer);
  if (ended) return;
  if (!pairCode && !session) return scanAgain("Scan to connect");

  const current = new WebSocket(`ws://${location.host}/link`);
  socket = current;
  // A phone that has left the Wi-Fi would otherwise wait for a minute.
  const giveUp = setTimeout(() => current.close(), 8000);
  current.onopen = () => tell({ type: "hello", pair: pairCode, session, device: device() });
  current.onmessage = ({ data }) => {
    if (current !== socket) return;
    clearTimeout(giveUp);
    hear(JSON.parse(data));
  };
  current.onclose = () => {
    clearTimeout(giveUp);
    if (current !== socket || ended) return;
    socket = null;
    run += 1;
    wake();
    $("peer").textContent = "Reconnecting…";
    if (attempts > 1) {
      say("Can't reach your PC", "Check that scan2pc is open and that both devices are on the same Wi-Fi.", true);
      buttons({ cancel: Boolean(transfer) });
    }
    retryTimer = setTimeout(connect, RETRY_MS[Math.min(attempts, RETRY_MS.length - 1)]);
    attempts += 1;
  };
}

function hear(message) {
  switch (message.type) {
    case "welcome": return welcome(message);
    case "denied": return scanAgain("This code has expired");
    case "waiting": return showWaiting();
    case "accepted":
      transfer.accepted = true;
      showSending();
      return void sendFiles();
    case "progress":
      if (!transfer) return;
      transfer.received[message.index] = message.received;
      showFile(message.index);
      showOverall();
      return wake();
    case "saved":
      if (!transfer) return;
      transfer.saved[message.index] = true;
      return showFile(message.index);
    case "shared": return showShared(message.files);
    case "completed": return finish("All done", "Your files are saved on your PC.");
    case "rejected": return finish("Not accepted", "The PC turned this down, or nobody answered in time.", true);
    case "cancelled": return finish("Cancelled", "Files that show Saved are on your PC. The rest were not sent.", true);
    case "failed": return finish("Couldn't send", `Stopped because ${message.reason}.`, true);
  }
}

function welcome({ session: key, pc, resume }) {
  attempts = 0;
  pairCode = null;
  session = key;
  memory.set(key);
  $("peer").textContent = pc;

  if (transfer && transfer.unsent) {
    transfer.unsent = false;
    return offer();
  }
  if (transfer && resume) {
    Object.assign(transfer, resume);
    listFiles();
    if (!resume.accepted) return showWaiting();
    showSending();
    return void sendFiles();
  }
  if (transfer) return finish("Transfer ended", "It stopped while this phone was disconnected. Check your PC to see what arrived.", true);
  // The page was reloaded, and Safari no longer has the files.
  if (resume) return tell({ type: "cancel" });
  if (outcome) showOutcome();
  else showReady();
}

function offer() {
  tell({ type: "offer", files: transfer.files.map(({ name, size }) => ({ name, size })) });
}

async function sendFiles() {
  run += 1;
  const mine = run;
  const stopped = () => mine !== run || !socket || socket.readyState !== WebSocket.OPEN;
  const { files, received, saved } = transfer;

  for (let index = 0; index < files.length; index += 1) {
    if (saved[index]) continue;
    tell({ type: "file", index });
    const file = files[index];
    let offset = received[index];
    while (offset < file.size) {
      while (offset - transfer.received[index] >= WINDOW) {
        await new Promise((resolve) => { wake = resolve; });
        if (stopped()) return;
      }
      let chunk;
      try {
        chunk = await file.slice(offset, offset + CHUNK).arrayBuffer();
      } catch {
        if (stopped()) return;
        tell({ type: "cancel" });
        return;
      }
      if (stopped()) return;
      socket.send(chunk);
      offset += chunk.byteLength;
    }
  }
}

// ---- Buttons ----

$("choose").onclick = () => $("picker").click();

$("picker").onchange = () => {
  const files = [...$("picker").files];
  $("picker").value = "";
  if (!files.length) return;
  transfer = {
    files,
    received: files.map(() => 0),
    saved: files.map(() => false),
    accepted: false,
    // Picking a video can take long enough for the connection to drop.
    unsent: !socket || socket.readyState !== WebSocket.OPEN,
  };
  listFiles();
  showWaiting();
  if (!transfer.unsent) offer();
};

$("cancel").onclick = () => {
  if (socket && socket.readyState === WebSocket.OPEN) return tell({ type: "cancel" });
  finish("Cancelled", "The PC will drop the unfinished files by itself.", true);
};

// Safari freezes the page in the background, so check as soon as it is back.
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState !== "visible" || ended) return;
  if (!socket || socket.readyState > WebSocket.OPEN) { attempts = 0; connect(); }
});

connect();
