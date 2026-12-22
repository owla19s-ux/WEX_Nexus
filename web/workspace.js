"use strict";
const $ = selector => document.querySelector(selector);
const form = $("form");
const input = $("#token");
const cards = ["run-01", "run-02"].map(run => {
  const element = $("template").content.firstElementChild.cloneNode(true);
  const find = selector => element.querySelector(selector);
  find("h2").textContent = run;
  const card = {run, find};
  find("button").onclick = () => read(card);
  find(".window").onsubmit = event => {
    event.preventDefault();
    readDetail(card, "window");
  };
  find(".window input").oninput = () => clearWindow(card);
  find(".queue button").onclick = () => readDetail(card, "queue");
  $("section").append(element);
  return card;
});
let token = "";

function reset(card, message, error = false) {
  card.request?.abort();
  card.request = null;
  card.generation = null;
  const {find} = card;
  clearWindow(card);
  card.queue?.abort();
  card.queue = null;
  find(".queue").hidden = true;
  find(".queue p").textContent = "";
  find("details").open = false;
  find("details").hidden = true;
  find(".details").hidden = true;
  for (const selector of ["b", ".archive", "svg", "dl", "footer"]) {
    find(selector).replaceChildren();
  }
  find(".note").textContent = message;
  find(".note").classList.toggle("error", error);
  find("button").disabled = !token;
}

function disconnect(message) {
  token = "";
  input.value = "";
  form.hidden = false;
  $("#actions").hidden = true;
  $("#message").textContent = message;
  cards.forEach(card => reset(card, "等待连接"));
}

function render({find}, status, provider) {
  const {summary, source, read_at_ms, finished} = status;
  const labels = ["成功", "失败", "中断", "尚无终态"];
  const counts = [summary.completed, summary.failed, summary.interrupted, summary.without_terminal_state];
  if (![...counts, summary.total].every(n => Number.isSafeInteger(n) && n >= 0)
      || counts.reduce((a,b) => a+b) !== summary.total) throw Error("counts");
  find(".note").textContent = (provider === "wex-sp" ? "WEX-SP" : "合成文件") + "　/　" + source + "　/　layout";
  find("b").textContent = summary.completed + " / " + summary.total;
  find(".archive").textContent = finished ? "已归档" : "尚未归档完";
  let x = 0;
  counts.forEach((count, i) => {
    const width = summary.total ? count * 100 / summary.total : 0;
    const rect = document.createElementNS("http://www.w3.org/2000/svg", "rect");
    rect.setAttribute("x", x);
    rect.setAttribute("width", width);
    rect.setAttribute("height", 3);
    find("svg").append(rect);
    x += width;
    const dt = document.createElement("dt");
    const dd = document.createElement("dd");
    dt.textContent = labels[i];
    dd.textContent = count;
    find("dl").append(dt, dd);
  });
  find("footer").textContent = "读取于 " + new Date(read_at_ms).toLocaleString("zh-CN");
  find(".queue").hidden = provider !== "wex-sp";
  find("details").hidden = provider !== "wex-sp" || !summary.total;
  find(".window input").max = summary.total - 1;
  find(".window input").value = "0";
  find(".details").hidden = false;
}

function clearWindow(card) {
  card.window?.abort();
  card.window = null;
  card.find(".result").textContent = "";
}

function queueText(queue) {
  const state = queue.blocked
    ? "已阻塞（失败 " + queue.failed + "，中断 " + queue.interrupted + "）"
    : "未阻塞";
  return "demo · " + state + " · " + (queue.finished ? "已归档" : "尚未归档完")
    + "。仅引用当前计划，不重复计数。";
}

function windowText({batch, batch_id, start, count}, index) {
  if (index < start || index >= start + count) throw Error("window");
  const state = batch ? (batch.finished ? "本批已归档" : "本批尚未归档") : "本批尚未提交";
  return batch_id + " · 序号 " + start + "–" + (start + count - 1) + " · " + state;
}

// Never render raw provider or filesystem diagnostics in a card.
async function reportFailure(card, key, controller, response) {
  if (response.status === 401) return disconnect("会话无效，请重新输入令牌。");
  const code = await response.text();
  if (card[key] !== controller) return;
  const messages = new Map([
    ["denied", "无权查看此运行"],
    ["verify_identity", "来源身份不符，请在本机核对登记目录。"],
    ["stale_response", "来源或授权已变化，请刷新计划。"],
    ["access_unavailable", "授权配置不可用，请检查本机配置。"],
    ["source_unavailable", "来源不可用，请检查目录和读取权限。"],
    ["runtime_unavailable", "WEX-SP 不可用，请检查本机程序。"],
    ["busy", "查询已满，请稍后刷新。"],
    ["runtime_timeout", "查询超时，请稍后刷新。"],
    ["output_limit", "查询结果超过容量限制。"],
    ["invalid_status", "上游结果不符合约定。"],
    ["runtime_failed", "WEX-SP 查询失败。"]
  ]);
  if (response.status === 502 && key !== "request") {
    const label = key === "queue" ? "队列不可用" : "批次不可用";
    card.find(key === "queue" ? ".queue p" : ".result").textContent =
      label + " · " + (messages.get(code) || "请刷新计划。");
    return;
  }
  reset(card, messages.get(code) || "查询失败，请刷新计划。", true);
}

async function readDetail(card, kind) {
  const {find, run} = card;
  const queue = kind === "queue";
  if (!token || find(queue ? ".queue" : "details").hidden) return;
  const index = find(".window input").valueAsNumber;
  if (!queue && (!Number.isSafeInteger(index) || index < 0)) return;
  card[kind]?.abort();
  const controller = new AbortController();
  card[kind] = controller;
  const timer = setTimeout(() => controller.abort(), 8000);
  const result = find(queue ? ".queue p" : ".result");
  const path = queue ? "/research-queue-status/" + run : "/research-window/" + run + "/" + index;
  result.textContent = "正在读取…";
  try {
    const response = await fetch(path, {
      headers: {Authorization: "Bearer " + token, "X-Nexus-Generation": card.generation},
      signal: controller.signal, cache: "no-store", redirect: "error"
    });
    if (card[kind] !== controller) return;
    if (!response.ok) return await reportFailure(card, kind, controller, response);
    const data = await response.json();
    if (card[kind] !== controller) return;
    if (data.generation !== card.generation) return reset(card, "来源或授权已变化，请刷新计划", true);
    if (data.run !== run) return reset(card, "运行引用不符", true);
    result.textContent = queue ? queueText(data.status) : windowText(data.status, index);
  } catch {
    if (card[kind] === controller) reset(card, "读取失败，请刷新计划", true);
  } finally {
    clearTimeout(timer);
  }
}

async function read(card) {
  if (!token) return;
  reset(card, "正在读取…");
  const controller = new AbortController();
  card.request = controller;
  const timer = setTimeout(() => controller.abort(), 8000);
  try {
    const response = await fetch("/progress/" + card.run, {
      headers: {Authorization: "Bearer " + token},
      signal: controller.signal, cache: "no-store", redirect: "error"
    });
    if (card.request !== controller) return;
    if (!response.ok) return await reportFailure(card, "request", controller, response);
    const data = await response.json();
    if (card.request !== controller) return;
    if (data.run !== card.run) return reset(card, "运行引用不符", true);
    card.generation = data.generation;
    render(card, data.status, data.provider);
  } catch {
    if (card.request === controller) reset(card, "读取失败，请检查连接和数据后刷新", true);
  } finally {
    clearTimeout(timer);
  }
}

function refresh() { cards.forEach(read); }
form.onsubmit = event => {
  event.preventDefault();
  token = input.value;
  input.value = "";
  form.hidden = true;
  $("#actions").hidden = false;
  $("#message").textContent = "手动刷新 · 各来源独立读取";
  refresh();
};
$("#refresh").onclick = refresh;
$("#leave").onclick = () => disconnect("已断开，页面数据已清除。");
window.addEventListener("pagehide", () => disconnect("请重新连接。"));
