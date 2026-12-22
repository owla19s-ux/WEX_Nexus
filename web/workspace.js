"use strict";
const $ = selector => document.querySelector(selector);
const form = $("form");
const input = $("#token");
let cards = [];
let discovery = null;
let selection = null;
let recipe = "";
let steps = null;
const providers = {"wex-sp":"WEX-SP", fixture:"合成文件", counts:"独立计数"};
const stepLabels = {"read-counts":"读取整体计数", "research-status":"读取计划",
  summarize:"汇总", describe:"生成说明", exceptions:"统计失败与中断"};


// A draft never becomes an execution request. Only a discovered recipe ID does.
const kinds = {run:"运行引用", counts:"完整计数", summary:"摘要", description:"说明"};

function clearBuilder() {
  $("#builder").hidden = true;
  $("#flow").replaceChildren();
  $("#preview").textContent = "";
  for (const id of ["apply", "restore", "export"]) {
    $("#" + id).onclick = null;
    $("#" + id).disabled = true;
  }
}

function editFlow(catalog, runs) {
  clearBuilder();
  const candidates = runs.filter(run => selection === null || selection.includes(run));
  if (!candidates.length) return;
  const definitions = Object.entries(catalog.compositions);
  const initial = steps || [];
  let draft = initial.slice();
  const flow = $("#flow");
  $("#builder").hidden = false;
  $("#restore").disabled = false;
  $("#restore").onclick = () => {
    draft = initial.slice();
    draw();
  };

  function draw(focusIndex) {
    flow.replaceChildren();
    let compatible = candidates;
    let inputType = "run";
    let canFinish = false;
    const chosen = [];
    for (let i = 0; ; i++) {
      const options = new Map();
      for (const run of compatible) {
        for (const step of catalog.steps_by_run[run]) {
          if (step.signature.input === inputType && !chosen.includes(step.id)) {
            options.set(step.id, step);
          }
        }
      }
      if (!options.size) break;
      if (i) {
        const arrow = document.createElement("i");
        arrow.textContent = "→";
        arrow.setAttribute("aria-hidden", "true");
        flow.append(arrow);
      }
      const label = document.createElement("label");
      const title = document.createElement("span");
      title.textContent = "0" + (i + 1) + " · " + kinds[inputType];
      const select = document.createElement("select");
      select.add(new Option(canFinish ? "保留摘要" : "选择步骤", ""));
      for (const id of options.keys()) select.add(new Option(stepLabels[id] || id, id));
      const step = options.get(draft[i]);
      select.value = step?.id || "";
      select.onchange = () => {
        draft = draft.slice(0, i);
        if (select.value) draft.push(select.value);
        draw(i);
      };
      const hint = document.createElement("small");
      hint.textContent = step ? "输出 · " + kinds[step.signature.output] :
        canFinish ? "可选 · 添加文字说明" : "必选";
      label.append(title, select, hint);
      flow.append(label);
      if (!step) break;
      chosen.push(step.id);
      compatible = compatible.filter(run =>
        catalog.steps_by_run[run].some(item => item.id === step.id));
      inputType = step.signature.output;
      canFinish = step.can_finish;
    }
    draft = chosen;
    if (focusIndex !== undefined) flow.querySelectorAll("select")[focusIndex]?.focus();
    const matches = definitions.filter(([, def]) =>
      JSON.stringify(def.steps) === JSON.stringify(chosen));
    const match = matches.find(([id]) => id === recipe) || matches[0];
    const state = !canFinish ? "请补全必选步骤" : match ? "已登记 · " + match[1].label :
      "尚未登记，可导出定义";
    $("#preview").textContent = state + "　｜　匹配 " + compatible.length + " / " +
      candidates.length + " 项 · " + compatible.join("、");
    $("#apply").disabled = !match || !canFinish;
    $("#apply").onclick = () => {
      if (!match || !canFinish) return;
      recipe = match[0];
      steps = chosen;
      $("#builder").open = false;
      refresh();
    };
    $("#export").disabled = !canFinish;
    $("#export").onclick = () => {
      if (!canFinish) return;
      let id = match?.[0] || chosen.join("-");
      if (!match) {
        const base = id;
        for (let n = 2; Object.hasOwn(catalog.compositions, id); n++) id = base + "-" + n;
      }
      const label = match?.[1].label || chosen.map(step => stepLabels[step]).join(" · ");
      downloadJSON([{id, label, steps: chosen}], "wex-composition.json");
    };
  }
  draw();
}

function createCard(run) {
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
}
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
  for (const selector of ["b", ".archive", "svg", "dl", ".description", "footer"]) {
    find(selector).replaceChildren();
  }
  find(".note").textContent = message;
  find(".note").classList.toggle("error", error);
  find("button").disabled = !token;
}

function disconnect(message) {
  token = "";
  $("#builder").open = false;
  input.value = "";
  form.hidden = false;
  $("#actions").hidden = true;
  $("#message").textContent = message;
  discovery?.abort();
  discovery = null;
  selection = null;
  recipe = "";
  steps = null;
  clearCards();
}

function render({find, actions}, status, provider) {
  const {summary, source, read_at_ms, finished} = status;
  const labels = ["成功", "失败", "中断", "尚无终态"];
  const counts = [summary.completed, summary.failed, summary.interrupted, summary.without_terminal_state];
  if (![...counts, summary.total].every(n => Number.isSafeInteger(n) && n >= 0)
      || counts.reduce((a,b) => a+b) !== summary.total) throw Error("counts");
  find(".note").textContent = providers[provider] + "　/　" + source + (provider === "counts" ? "" : "　/　layout");
  find("b").textContent = summary.completed + " / " + summary.total;
  find(".archive").textContent = finished == null ? "归档状态未知" : finished ? "已归档" : "尚未归档完";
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
  find(".description").textContent = status.description || "";
  find("footer").textContent = "读取于 " + new Date(read_at_ms).toLocaleString("zh-CN");
  find(".queue").hidden = !actions.includes("research-queue-status");
  find("details").hidden = !actions.includes("research-window") || !summary.total;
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
  if (response.status === 403) {
    reset(card, "无权查看此运行", true);
    $("#save").disabled = true;
    $("#message").textContent = "权限已变化，刷新全部后可重新选择运行。";
    return;
  }
  const messages = new Map([
    ["verify_identity", "来源身份不符，请在本机核对登记目录。"],
    ["stale_response", "来源或授权已变化，请刷新计划。"],
    ["access_unavailable", "授权配置不可用，请检查本机配置。"],
    ["source_unavailable", "来源不可用，请检查目录和读取权限。"],
    ["runtime_unavailable", "WEX-SP 不可用，请检查本机程序。"],
    ["busy", "查询已满，请稍后刷新。"],
    ["runtime_timeout", "查询超时，请稍后刷新。"],
    ["output_limit", "查询结果超过容量限制。"],
    ["invalid_counts", "终态项数超过总数，请核对来源。"],
    ["invalid_population", "需要完整范围及总数、成功、失败、中断四项非负整数。"],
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
    const path = recipe ? "/compositions/" + recipe + "/" : "/progress/";
    const response = await fetch(path + card.run, {
      headers: {Authorization: "Bearer " + token},
      signal: controller.signal, cache: "no-store", redirect: "error"
    });
    if (card.request !== controller) return;
    if (!response.ok) return await reportFailure(card, "request", controller, response);
    const data = await response.json();
    if (card.request !== controller) return;
    if (data.run !== card.run) return reset(card, "运行引用不符", true);
    card.actions = data.actions;
    card.generation = data.generation;
    render(card, data.status, data.provider);
  } catch {
    if (card.request === controller) reset(card, "读取失败，请检查连接和数据后刷新", true);
  } finally {
    clearTimeout(timer);
  }
}

function clearCards() {
  clearBuilder();
  cards.forEach(card => reset(card, ""));
  cards = [];
  $("section").replaceChildren();
  $("#save").disabled = true;
  $("#pipeline").hidden = true;
  $("#pipeline").textContent = "";
  $("#mode").hidden = true;
  $("#recipe").replaceChildren();
  $("#choose").replaceChildren();
  $("#choose").hidden = true;
}

async function refresh() {
  discovery?.abort();
  clearCards();
  const controller = new AbortController();
  discovery = controller;
  const timer = setTimeout(() => controller.abort(), 8000);
  $("#message").textContent = "正在核对可见运行…";
  try {
    const response = await fetch("/capabilities", {
      headers: {Authorization: "Bearer " + token},
      signal: controller.signal, cache: "no-store", redirect: "error"
    });
    if (controller !== discovery) return;
    if (response.status === 401) return disconnect("会话无效，请重新输入令牌。");
    if (!response.ok) throw Error("discovery");
    const catalog = await response.json();
    if (controller !== discovery) return;
    const runs = catalog.runs.filter(run => catalog.actions_by_run[run].includes("progress"));
    const select = $("#recipe");
    select.add(new Option("进度计数", ""));
    for (const [id, item] of Object.entries(catalog.compositions)) {
      select.add(new Option(item.label, id));
    }
    $("#mode").hidden = !runs.length || (!recipe && select.length === 1);
    if (runs.length && recipe) {
      const found = Object.hasOwn(catalog.compositions, recipe);
      const current = found && catalog.compositions[recipe].steps;
      if (!found || (steps && JSON.stringify(steps) !== JSON.stringify(current))) {
        const missing = new Option("组合不可用", "!");
        missing.disabled = true;
        select.add(missing);
        missing.selected = true;
        $("#message").textContent = found ? "组合步骤已变化，请重新选择查看方式。" :
          "本机未登记此组合，请选择其他查看方式。";
        return;
      }
      steps = current;
    }
    select.value = recipe;
    const compatible = runs.filter(run => !recipe || catalog.compositions_by_run[run].includes(recipe));
    const visible = selection === null ? compatible : selection.filter(run => compatible.includes(run));
    if (recipe && steps && runs.length) {
      const planOnly = steps[0] === "research-status";
      $("#pipeline").textContent = (planOnly ? "输入：完整计划" : "输入：同一范围的整体计数")
        + "　·　" + steps.map(step => stepLabels[step] || step).join(" → ");
      $("#pipeline").hidden = false;
    }
    const chooser = $("#choose");
    chooser.hidden = runs.length === 0;
    for (const run of runs) {
      const label = document.createElement("label");
      const box = document.createElement("input");
      box.type = "checkbox";
      box.value = run;
      box.disabled = !compatible.includes(run);
      box.checked = visible.includes(run);
      box.onchange = () => {
        selection = Array.from(chooser.querySelectorAll("input:checked"), item => item.value);
        refresh();
      };
      label.append(box, run + " · " + providers[catalog.providers[run]] +
        (box.disabled ? "（此组合不可用）" : ""));
      chooser.append(label);
    }
    editFlow(catalog, runs);
    cards = visible.map(createCard);
    $("#save").disabled = !cards.length;
    $("#message").textContent = !runs.length ? "当前没有获准查看的运行。" :
      selection && selection.length !== visible.length ? "部分运行不可用或未获授权，仅显示获准的运行。" :
      !cards.length ? "请选择要查看的运行。" : "手动刷新 · 各来源独立读取";
    // Avoid flooding the four SP process slots when a registry has many runs.
    const pending = cards.slice();
    async function worker() {
      while (controller === discovery && pending.length) await read(pending.shift());
    }
    clearTimeout(timer);
    await Promise.all(Array.from({length: Math.min(4, pending.length)}, worker));
  } catch {
    if (controller === discovery) {
      clearCards();
      $("#message").textContent = "无法读取授权列表，请检查连接和本机配置后刷新。";
    }
  } finally {
    clearTimeout(timer);
  }
}

$("#recipe").onchange = event => {
  steps = null;
  recipe = event.target.value;
  refresh();
};

$("#save").onclick = () => {
  const view = {format: "wex-progress-v1", runs: cards.map(card => card.run)};
  if (recipe) {
    view.format = "wex-progress-v2";
    view.composition = recipe;
    view.steps = steps;
  }
  downloadJSON(view, "wex-progress.json");
};

function downloadJSON(view, filename) {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(new Blob([JSON.stringify(view)], {type: "application/json"}));
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
};

$("#load").onclick = () => $("#file").click();
$("#file").onchange = async event => {
  const file = event.target.files[0];
  event.target.value = "";
  if (!file || !token) return;
  const session = discovery;
  try {
    if (file.size > 4096) throw Error("size");
    const view = JSON.parse(await file.text());
    if (discovery !== session) return;
    const legacy = view.format === "wex-progress-v1" && Object.keys(view).length === 2;
    const named = view.format === "wex-progress-v2" && Object.keys(view).length === 4 &&
      Array.isArray(view.steps) && view.steps.every(step => typeof step === "string") &&
      typeof view.composition === "string" && /^[a-z0-9-]{1,48}$/.test(view.composition);
    if ((!legacy && !named) ||
        !Array.isArray(view.runs) || !view.runs.length ||
        view.runs.some(run => typeof run !== "string" || !/^run-[0-9]+$/.test(run)) ||
        new Set(view.runs).size !== view.runs.length) throw Error("format");
    steps = named ? view.steps : null;
    recipe = named ? view.composition : "";
    selection = view.runs;
    refresh();
  } catch {
    if (discovery === session) $("#message").textContent = "无法载入对照文件，请检查格式。";
  }
};
$("#all").onclick = () => { selection = null; refresh(); };
form.onsubmit = event => {
  event.preventDefault();
  token = input.value;
  input.value = "";
  form.hidden = true;
  $("#actions").hidden = false;
  refresh();
};
$("#refresh").onclick = refresh;
$("#leave").onclick = () => disconnect("已断开，页面数据已清除。");
window.addEventListener("pagehide", () => disconnect("请重新连接。"));
