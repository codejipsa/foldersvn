// Copyright 2026 코드집사 (codejipsa)
// https://github.com/codejipsa/foldersvn
// SPDX-License-Identifier: Apache-2.0
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

// Windows long path prefixes (\?\) are used only inside the program; the screen shows normal paths.
const BS = "\\";
const VERBATIM = `${BS}${BS}?${BS}`;

function displayPath(path) {
  const text = String(path ?? "");
  if (text.startsWith(`${VERBATIM}UNC${BS}`)) return BS + text.slice(VERBATIM.length + 3);
  return text.startsWith(VERBATIM) ? text.slice(VERBATIM.length) : text;
}

/** Converts paths in error messages to normal paths too. Paths inside quotes have each `\` doubled. */
function displayText(message) {
  const doubled = VERBATIM.replaceAll(BS, BS + BS);
  return String(message ?? "")
    .replaceAll(`"${doubled}UNC${BS}${BS}`, `"${BS}${BS}${BS}${BS}`)
    .replaceAll(`"${doubled}`, '"')
    .replace(/"[^"\n]*"/g, (quoted) => quoted.replaceAll(BS + BS, BS))
    .replaceAll(`${VERBATIM}UNC${BS}`, BS + BS)
    .replaceAll(VERBATIM, "");
}

// Block browser reload of the whole page. It would lose in-progress task display and check results.
window.addEventListener("keydown", (e) => {
  const key = e.key.toLowerCase();
  if (key === "f5" || ((e.ctrlKey || e.metaKey) && key === "r")) {
    e.preventDefault();
    e.stopPropagation();
  }
}, true);

const showAlert = window.alert.bind(window);
window.alert = (message) => showAlert(displayText(message));

const state = {
  projects: [],
  selectedPath: null,
  view: "home", // "home" | "project"
};

const calState = {
  year: null,
  month: null,
  data: null,
  selectedDate: null,
  today: null,
};

// 2026-12-08: Weekday and month names and date display follow the UI language. Korean keeps the existing format.
const IS_EN = I18N.lang === "en";
const WEEKDAYS = IS_EN ? ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] : ["일", "월", "화", "수", "목", "금", "토"];
const MONTHS_EN = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DATE_LOCALE = IS_EN ? "en-US" : undefined;

// 2026-12-08: Count phrases. In English, when n is 1 the dictionary entry "<key>|one" is used (based on params.n).
function tn(ko, params) {
  const one = `${ko}|one`;
  if (IS_EN && Number(params.n) === 1 && I18N.has(one)) return t(one, params);
  return t(ko, params);
}

// 2026-12-08: When the same Korean maps to different English per screen, the dictionary entry "<key>|<context>" is tried first.
function tc(ko, context) {
  const key = `${ko}|${context}`;
  return IS_EN && I18N.has(key) ? t(key) : t(ko);
}

// 2026-12-08: Automatic snapshot descriptions stored in Korean by the backend are translated for display on the English UI only. Stored values are unchanged.
const AUTO_NOTES_EN = [
  [/^자동 스냅샷 \((\d+)개 변경 이벤트\)$/, (m) => `Auto snapshot (${m[1]} change ${m[1] === "1" ? "event" : "events"})`],
  [/^자동 스냅샷 \(감시 오류 후 확인\)$/, () => "Auto snapshot (check after watch error)"],
  [/^자동 스냅샷 \(다시 확인\)$/, () => "Auto snapshot (recheck)"],
  [/^수동 스냅샷$/, () => "Manual snapshot"],
  [/^초기 등록 스냅샷$/, () => "Initial snapshot at registration"],
  [/^다시 등록 스냅샷$/, () => "Snapshot at re-registration"],
  [/^오프라인 중 변경 자동 감지$/, () => "Changes detected while the app was off"],
  [/^정밀 검사로 변경 감지$/, () => "Changes found by full scan"],
  [/^변경 확인으로 감지$/, () => "Changes found by check"],
  [/^보관소 변경 후 첫 스냅샷$/, () => "First snapshot after storage change"],
  [/^새로 시작한 첫 스냅샷$/, () => "First snapshot after starting fresh"],
  [/^롤백 → 스냅샷 #(\d+)$/, (m) => `Rollback → snapshot #${m[1]}`],
  [/^선택 복원 → 스냅샷 #(\d+) 일부 파일$/, (m) => `Selective restore → some files of snapshot #${m[1]}`],
  [/^롤백 전 자동 보존 \(#(\d+) 로 복구\)$/, (m) => `Auto-saved before rollback (restoring #${m[1]})`],
  [/^선택 복원 전 자동 보존 \(#(\d+) 일부 파일 복구\)$/, (m) => `Auto-saved before selective restore (some files of #${m[1]})`],
  [/^멈춘 롤백을 이어서 하기 전 자동 보존 \(#(\d+) 로 복구\)$/, (m) => `Auto-saved before resuming the stopped rollback (restoring #${m[1]})`],
  [/^멈춘 롤백을 취소하기 전 자동 보존 \(#(\d+) 로 복구\)$/, (m) => `Auto-saved before canceling the stopped rollback (restoring #${m[1]})`],
  [/^되돌리기 전 자동 보존 \(#(\d+) 로 복구\)$/, (m) => `Auto-saved before undo (restoring #${m[1]})`],
  [/^다시하기 전 자동 보존 \(#(\d+) 로 복구\)$/, (m) => `Auto-saved before redo (restoring #${m[1]})`],
];

function noteText(note) {
  const text = String(note ?? "");
  if (!IS_EN) return text;
  for (const [pattern, english] of AUTO_NOTES_EN) {
    const m = text.match(pattern);
    if (m) return english(m);
  }
  return text;
}

// 2026-12-08: Elements holding user data (names, paths, notes) are excluded from UI translation.
function skipI18n(el) {
  el.setAttribute("data-i18n-skip", "");
  return el;
}

const $projectList = document.getElementById("project-list");
const $projectView = document.getElementById("project-view");
const $calendarView = document.getElementById("calendar-view");
const $navHome = document.getElementById("nav-home");
const $calTitle = document.getElementById("cal-title");
const $calGrid = document.getElementById("cal-grid");
const $calPrev = document.getElementById("cal-prev");
const $calNext = document.getElementById("cal-next");
const $calToday = document.getElementById("cal-today");
const $dayDetail = document.getElementById("day-detail");
const $dayDetailTitle = document.getElementById("day-detail-title");
const $dayDetailBody = document.getElementById("day-detail-body");
const $btnBackHome = document.getElementById("btn-back-home");
const $projName = document.getElementById("proj-name");
const $projPath = document.getElementById("proj-path");
const $projPending = document.getElementById("proj-pending");
const $toast = document.getElementById("toast");
const $diffModal = document.getElementById("diff-modal");
const $diffBody = document.getElementById("diff-body");
const $diffFilePath = document.getElementById("diff-file-path");
const $diffSnapInfo = document.getElementById("diff-snap-info");
const $diffBadge = document.getElementById("diff-change-badge");
const $btnDiffExplorer = document.getElementById("btn-diff-explorer");
const $btnDiffFolder = document.getElementById("btn-diff-folder");
const $btnDiffClose = document.getElementById("btn-diff-close");

const diffState = {
  open: false,
  filePath: null,
  snapshotId: null,
};

const projState = {
  dates: null,
  events: [],
  calYear: null,
  calMonth: null,
  cal: null,
  selectedDate: null,
  /** 2026-12-03: Overview: shows only dates with snapshots or notes. Kept when switching projects. */
  collect: false,
  collectDays: null,
  collectRequest: 0,
};

const eventModalState = {
  open: false,
  editingId: null,
};

const datesModalState = {
  open: false,
};

const $projDday = document.getElementById("proj-dday");
const $projRange = document.getElementById("proj-range");
const $btnSetDates = document.getElementById("btn-set-dates");
const $projCalTitle = document.getElementById("proj-cal-title");
const $projCalGrid = document.getElementById("proj-cal-grid");
const $projCalPrev = document.getElementById("proj-cal-prev");
const $projCalNext = document.getElementById("proj-cal-next");
const $projCalToday = document.getElementById("proj-cal-today");
const $projCalCollect = document.getElementById("proj-cal-collect");
const $projCollect = document.getElementById("proj-collect");
const $projCalGridWrap = $projCalGrid.closest(".cal-grid-wrap");
const $projCalMonthNav = $projCalTitle.closest(".cal-month-nav");
const $projDayTitle = document.getElementById("proj-day-title");
const $projDayBody = document.getElementById("proj-day-body");
const $projMonthEvents = document.getElementById("proj-month-events");
const $btnAddEvent = document.getElementById("btn-add-event");

const $eventModal = document.getElementById("event-modal");
const $eventModalTitle = document.getElementById("event-modal-title");
const $eventTitle = document.getElementById("event-title");
const $eventDue = document.getElementById("event-due");
const $eventDueNone = document.getElementById("event-due-none");
const $eventDesc = document.getElementById("event-desc");

function applyDueNoneState() {
  const none = $eventDueNone.checked;
  $eventDue.disabled = none;
  if (none) $eventDue.classList.add("disabled"); else $eventDue.classList.remove("disabled");
}
$eventDueNone.addEventListener("change", applyDueNoneState);
const $eventStatusRow = document.getElementById("event-status-row");
const $btnEventSave = document.getElementById("btn-event-save");
const $btnEventDelete = document.getElementById("btn-event-delete");

const $datesModal = document.getElementById("dates-modal");
const $datesStart = document.getElementById("dates-start");
const $datesEnd = document.getElementById("dates-end");
const $datesStartNone = document.getElementById("dates-start-none");
const $datesEndNone = document.getElementById("dates-end-none");

function applyDatesNoneState() {
  $datesStart.disabled = $datesStartNone.checked;
  $datesStart.classList.toggle("disabled", $datesStartNone.checked);
  $datesEnd.disabled = $datesEndNone.checked;
  $datesEnd.classList.toggle("disabled", $datesEndNone.checked);
}
$datesStartNone.addEventListener("change", applyDatesNoneState);
$datesEndNone.addEventListener("change", applyDatesNoneState);

// ---- 2026-12-04: Period calculation, maintenance, handover ----

const $maintOn = document.getElementById("maint-on");
const $maintFields = document.getElementById("maint-fields");
const $maintStart = document.getElementById("maint-start");
const $maintEnd = document.getElementById("maint-end");
const $handoverList = document.getElementById("handover-list");

function ymdParts(text) {
  return String(text).split("-").map((x) => parseInt(x, 10));
}

function addDaysYmd(text, n) {
  const [y, m, d] = ymdParts(text);
  return new Date(Date.UTC(y, m - 1, d + n)).toISOString().slice(0, 10);
}

function daysBetweenYmd(a, b) {
  const [y1, m1, d1] = ymdParts(a);
  const [y2, m2, d2] = ymdParts(b);
  return Math.round((Date.UTC(y2, m2 - 1, d2) - Date.UTC(y1, m1 - 1, d1)) / 86400000);
}

/** 2026-12-04: Period counted including both start and end dates. Jan 1 to Jun 30 is 6 months (181 days). */
function periodText(start, end) {
  if (!start || !end || start > end) return "";
  const after = addDaysYmd(end, 1);
  const [y1, m1, d1] = ymdParts(start);
  const [y2, m2, d2] = ymdParts(after);
  let months = (y2 - y1) * 12 + (m2 - m1);
  let days = d2 - d1;
  if (days < 0) {
    months -= 1;
    // 2026-12-04: Adds the day count of the month before the month containing the day after the end.
    days += new Date(Date.UTC(y2, m2 - 1, 0)).getUTCDate();
  }
  const parts = [];
  const years = Math.floor(months / 12);
  const total = daysBetweenYmd(start, after);
  if (IS_EN) {
    // 2026-12-08: English uses singular and plural units. "6 months (181 days)".
    const unit = (n, one, many) => `${n} ${n === 1 ? one : many}`;
    if (years) parts.push(unit(years, "year", "years"));
    if (months % 12) parts.push(unit(months % 12, "month", "months"));
    if (days || parts.length === 0) parts.push(unit(days, "day", "days"));
    return `${parts.join(" ")} (${unit(total, "day", "days")})`;
  }
  if (years) parts.push(`${years}년`);
  if (months % 12) parts.push(`${months % 12}개월`);
  if (days || parts.length === 0) parts.push(`${days}일`);
  return `${parts.join(" ")} (${total}일)`;
}

/** 2026-12-04: Maintenance start date. If not set, the day after development ends. */
function maintStartOf(dates) {
  const m = dates && dates.maintenance;
  if (!m) return null;
  if (m.start) return m.start;
  return dates.end_date ? addDaysYmd(dates.end_date, 1) : null;
}

function devSummary(dates, today) {
  const s = dates.start_date;
  const e = dates.end_date;
  if (!s && !e) return "";
  if (s && e) {
    const whole = periodText(s, e);
    if (today > e) return t("개발 {s} ~ {e} · 개발기간 {whole} · 완료", { s, e, whole });
    if (today < s) return t("개발 {s} ~ {e} · 예정 {whole} · 시작 D-{v}", { s, e, whole, v: daysBetweenYmd(today, s) });
    return t("개발 {s} ~ {e} · 전체 {whole} · 지금까지 {v}", { s, e, whole, v: periodText(s, today) });
  }
  if (s) return today < s ? t("개발 {s}부터 예정", { s }) : t("개발 {s} ~ 진행 중 · 지금까지 {v}", { s, v: periodText(s, today) });
  return t("개발 ~ {e} 종료 예정", { e });
}

function maintSummary(dates, today) {
  const m = dates.maintenance;
  if (!m) return "";
  const start = maintStartOf(dates);
  if (!start) return t("유지보수 · 시작일 미정 (개발 종료일을 넣거나 시작일을 지정하세요)");
  if (today < start) return m.end ? t("유지보수 {start}부터 예정 ~ {end} 마감", { start, end: m.end }) : t("유지보수 {start}부터 예정", { start });
  if (!m.end) return t("유지보수 {start} ~ 현재 진행 중 · {v}째", { start, v: periodText(start, today) });
  if (m.end < start) return t("유지보수 {start} ~ {end} · 마감일이 시작일보다 빠릅니다", { start, end: m.end });
  if (today > m.end) return t("유지보수 {start} ~ {end} 마감 · 유지기간 {v}", { start, end: m.end, v: periodText(start, m.end) });
  return t("유지보수 {start} ~ {end} 마감 예정 · 지금까지 {v} · 마감 D-{v2}", { start, end: m.end, v: periodText(start, today), v2: daysBetweenYmd(today, m.end) });
}

function handoverText(h) {
  const who = `${h.from || "?"} → ${h.to || "?"}`;
  // 2026-12-04: Received records are labeled as taken over and handed-over records as handed over.
  const label = h.kind === "take" ? t("인수(넘겨받음)") : t("인계(넘겨줌)");
  return `${label} ${h.date || t("날짜 미정")} · ${who}${h.note ? ` · ${h.note}` : ""}`;
}

function datesFromModal() {
  const startMode = document.querySelector('input[name="maint-start-mode"]:checked').value;
  const endMode = document.querySelector('input[name="maint-end-mode"]:checked').value;
  return {
    start_date: $datesStartNone.checked ? null : $datesStart.value || null,
    end_date: $datesEndNone.checked ? null : $datesEnd.value || null,
    maintenance: $maintOn.checked
      ? { start: startMode === "date" ? $maintStart.value || null : null, end: endMode === "date" ? $maintEnd.value || null : null }
      : null,
    handovers: [...$handoverList.querySelectorAll(".handover-row")].map((row) => ({
      kind: row.querySelector(".ho-kind").value,
      date: row.querySelector(".ho-date").value || null,
      from: row.querySelector(".ho-from").value,
      to: row.querySelector(".ho-to").value,
      note: row.querySelector(".ho-note").value,
    })),
  };
}

function refreshDatesModalSummary() {
  const today = (projState.dates && projState.dates.today) || calState.today || new Date().toISOString().slice(0, 10);
  const d = datesFromModal();
  const startMode = document.querySelector('input[name="maint-start-mode"]:checked').value;
  const endMode = document.querySelector('input[name="maint-end-mode"]:checked').value;
  $maintFields.classList.toggle("disabled", !$maintOn.checked);
  for (const el of $maintFields.querySelectorAll("input")) el.disabled = !$maintOn.checked;
  if ($maintOn.checked) {
    $maintStart.disabled = startMode !== "date";
    $maintEnd.disabled = endMode !== "date";
  }
  document.getElementById("dates-dev-summary").textContent = devSummary(d, today);
  document.getElementById("maint-summary").textContent = $maintOn.checked ? maintSummary(d, today) : "";
}

function addHandoverRow(h = {}) {
  const row = scopeElement("div", "handover-row", "");
  const field = (cls, type, value, placeholder) => {
    const input = document.createElement("input");
    input.type = type;
    input.className = cls;
    input.value = value || "";
    if (placeholder) input.placeholder = placeholder;
    if (type === "date") {
      input.min = "1900-01-01";
      input.max = "9999-12-31";
      input.title = t("넘긴 날짜");
    } else {
      input.maxLength = 500;
    }
    return input;
  };
  const kind = document.createElement("select");
  kind.className = "ho-kind";
  for (const [value, label] of [["give", t("넘겨줌")], ["take", t("넘겨받음")]]) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = label;
    kind.append(option);
  }
  kind.value = h.kind === "take" ? "take" : "give";
  kind.title = t("넘겨줌: 내가 맡던 것을 다른 사람에게 / 넘겨받음: 전 담당자(퇴사자 등)에게서 받음");
  const remove = scopeElement("button", "ghost-sm ho-remove", t("삭제"));
  remove.type = "button";
  remove.addEventListener("click", () => row.remove());
  const from = field("ho-from", "text", h.from, "");
  const to = field("ho-to", "text", h.to, "");
  // 2026-12-04: Changes the field hint text according to the kind.
  const hint = () => {
    const take = kind.value === "take";
    from.placeholder = take ? t("전 담당자 (퇴사자 등)") : t("담당자 (나)");
    to.placeholder = take ? t("넘겨받은 사람 (나)") : t("넘겨받은 사람");
  };
  kind.addEventListener("change", hint);
  hint();
  row.append(
    kind,
    field("ho-date", "date", h.date, ""),
    from,
    scopeElement("span", "ho-arrow", "→"),
    to,
    field("ho-note", "text", h.note, t("메모 (선택)")),
    remove,
  );
  $handoverList.append(row);
  return row;
}

$maintOn.addEventListener("change", refreshDatesModalSummary);
document.getElementById("dates-modal").addEventListener("input", refreshDatesModalSummary);
document.getElementById("dates-modal").addEventListener("change", refreshDatesModalSummary);
document.getElementById("btn-handover-add").addEventListener("click", async () => {
  const today = await ensureToday();
  const row = addHandoverRow({ date: today || "" });
  row.querySelector(".ho-from").focus();
});
const $btnDatesSave = document.getElementById("btn-dates-save");

const $renameModal = document.getElementById("rename-modal");
const $renameInput = document.getElementById("rename-input");
const $renameFolderHint = document.getElementById("rename-folder-hint");
const $btnRenameSave = document.getElementById("btn-rename-save");

const renameModalState = {
  open: false,
  projectPath: null,
};

let ctxMenuEl = null;

let projectsRequest = 0;
// Before the first list arrives, the state is loading, not empty.
let projectsLoaded = false;

// Change counts are tracked separately from the list. Reloading the list still shows the last counted values.
const pendingCounts = new Map();
const pendingChecking = new Set();
const pendingErrors = new Map(); // project → reason the check failed
let pendingRequest = 0;

function applyPendingCounts() {
  for (const p of state.projects) {
    if (pendingCounts.has(p.path)) p.pending_changes = pendingCounts.get(p.path);
  }
}

function renderProjectPending(info) {
  const count = info ? info.pending_changes : null;
  if (info && pendingErrors.has(info.path) && !pendingChecking.has(info.path)) {
    $projPending.textContent = t("변경 사항을 확인하지 못했습니다");
  } else if (count > 0) {
    $projPending.textContent = tn("{n}개 미반영 변경", { n: count });
  } else if (info && count == null && pendingChecking.has(info.path)) {
    $projPending.textContent = t("변경 사항 확인 중…");
  } else {
    $projPending.textContent = "";
  }
  $projPending.classList.toggle("hidden", $projPending.textContent === "");
}

/** Counts projects one at a time. The first pass reads all files and can take long. */
const pendingInFlight = new Map(); // project → counting request in flight
// Nothing is counted until the startup check mode is set, so no files are read before an answer.
let countsAllowed = false;

function allowPendingCounts() {
  if (countsAllowed) return;
  countsAllowed = true;
  refreshPendingCounts();
}

/** With `only`, counts only that project. Does not interrupt counting of other projects. */
async function refreshPendingCounts(only = null) {
  // Projects checked manually or with a new snapshot are counted regardless of the startup mode.
  if (!countsAllowed && !only) return;
  const request = only ? pendingRequest : ++pendingRequest;
  // Projects not checked at startup are not counted. They are checked when opened or via "Check now".
  // Unconfirmed projects are shown only as "Before baseline", so they are not counted.
  const targets = state.projects
    .filter((p) => !p.link_missing && !p.awaiting_baseline && (p.startup_check !== false || pendingCounts.has(p.path)))
    .filter((p) => !only || only.includes(p.path))
    .map((p) => p.path);
  if (!only) {
    // Keeps a "Checking" mark from remaining on projects dropped from the target set.
    for (const path of [...pendingChecking]) {
      if (!targets.includes(path) && !pendingInFlight.has(path)) pendingChecking.delete(path);
    }
  }
  for (const path of targets) pendingChecking.add(path);
  renderProjectList();
  for (const path of targets) {
    let count = null;
    let failure = null;
    try {
      // Even if refresh is pressed repeatedly, a project being counted waits for that result.
      let counting = pendingInFlight.get(path);
      if (!counting) {
        const first = !pendingCounts.has(path);
        counting = invoke("get_pending_changes", { projectPath: path, first }).finally(() => pendingInFlight.delete(path));
        pendingInFlight.set(path, counting);
      }
      count = await counting;
    } catch (e) {
      failure = String(e);
    }
    // Results already counted are kept even if a new count started.
    pendingChecking.delete(path);
    pendingCounts.set(path, count);
    if (failure) pendingErrors.set(path, failure);
    else pendingErrors.delete(path);
    if (!only && request !== pendingRequest) {
      applyPendingCounts();
      return;
    }
    applyPendingCounts();
    renderProjectList();
    if (state.selectedPath === path) {
      renderProjectPending(state.projects.find((p) => p.path === path));
    }
  }
}

async function refreshProjects(options = {}) {
  const request = ++projectsRequest;
  try {
    const [projects, colors, stages] = await Promise.all([
      invoke("list_projects"),
      invoke("get_project_colors").catch(() => null),
      invoke("get_project_stages").catch(() => null),
    ]);
    // A query sent earlier that finishes late does not overwrite the latest list.
    if (request !== projectsRequest) return;
    if (colors && setProjectColors(colors)) {
      // Redraw if the calendar was drawn before colors arrived or the colors changed.
      loadCalendar();
      if (calState.selectedDate) renderDayDetail(calState.selectedDate);
    }
    state.projects = projects;
    if (stages) setProjectStages(stages);
    projectsLoaded = true;
    applyPendingCounts();
    renderProjectList();
    refreshPendingCounts(options.only || null);
    if (state.selectedPath && state.view === "project") {
      const stillThere = state.projects.find((p) => p.path === state.selectedPath);
      if (stillThere) {
        await selectProject(state.selectedPath);
      } else {
        state.selectedPath = null;
        showHome();
      }
    }
  } catch (e) {
    projectsLoaded = true;
    renderProjectList();
    toast(t("목록 조회 실패: {e}", { e }), true);
  }
  await checkMissingStore();
}

let backupFailures = {};
let failuresRequest = 0;

async function refreshBackupFailures() {
  const request = ++failuresRequest;
  try {
    const failures = await invoke("list_backup_failures");
    if (request !== failuresRequest) return;
    const added = Object.keys(failures).filter((path) => !backupFailures[path]);
    backupFailures = failures;
    renderProjectList();
    renderBackupBanner();
    if (added.length > 0) {
      toast(t("백업 실패 · {v}", { v: added.map((path) => path.split(/[\\/]/).pop()).join(", ") }), true);
    }
  } catch (e) {
    toast(t("백업 상태 조회 실패: {e}", { e }), true);
  }
}

function renderBackupBanner() {
  const info = state.projects.find((p) => p.path === state.selectedPath);
  // When the storage folder is disconnected, only the storage folder search notice, which offers a fix, is shown.
  const message = info && !info.link_missing ? backupFailures[info.path] : null;
  document.getElementById("proj-backup-error").textContent = message || "";
  document.getElementById("proj-backup-banner").classList.toggle("hidden", !message);
}

function renderProjectList() {
  // 2026-12-04: Redrawing during a drag would remove the dragged row, so redraw after drop.
  if (projectDrag && projectDrag.active) {
    projectDrag.rerender = true;
    return;
  }
  $projectList.innerHTML = "";
  if (state.projects.length === 0 && !projectsLoaded) {
    $projectList.innerHTML = `<li class="list-loading muted">${t("프로젝트 목록을 불러오는 중입니다…")}</li>`;
    return;
  }
  state.projects.forEach((p, index) => {
    const li = document.createElement("li");
    if (p.path === state.selectedPath) li.classList.add("active");
    li.dataset.path = p.path;
    const stage = projectStages.get(p.path);
    if (stage === "done") li.classList.add("is-done");

    const name = document.createElement("div");
    name.className = "proj-name";
    const title = document.createElement("span");
    title.className = "proj-title";
    title.append(projectDot(p.path), document.createTextNode(p.name));
    skipI18n(title);
    name.appendChild(title);
    if (p.link_missing) {
      const badge = document.createElement("span");
      badge.className = "badge badge-warn";
      badge.textContent = t("끊김");
      badge.title = t("보관소를 찾을 수 없어 자동 백업이 중지됐습니다.");
      name.appendChild(badge);
    } else if (backupFailures[p.path]) {
      const badge = document.createElement("span");
      badge.className = "badge badge-warn";
      badge.textContent = t("백업 실패");
      badge.title = backupFailures[p.path];
      name.appendChild(badge);
    } else if (p.restore_pending) {
      const badge = document.createElement("span");
      badge.className = "badge badge-warn";
      badge.textContent = t("롤백 중단");
      badge.title = t("롤백이 끝나지 않았습니다. 이어서 롤백하거나 롤백 전으로 되돌리세요.");
      name.appendChild(badge);
    } else if (p.awaiting_baseline) {
      const badge = document.createElement("span");
      badge.className = "badge badge-baseline";
      badge.textContent = t("확정 전");
      badge.title = t("자동 백업 꺼짐. 최초 확정하면 시작됩니다.");
      name.appendChild(badge);
    } else if (pendingErrors.has(p.path) && !pendingChecking.has(p.path)) {
      const badge = document.createElement("span");
      badge.className = "badge badge-warn";
      badge.textContent = t("확인 실패");
      badge.title = t("{v}\n오른쪽 클릭 → 지금 확인으로 다시 시도할 수 있습니다.", { v: displayText(pendingErrors.get(p.path)) });
      name.appendChild(badge);
    } else if (p.startup_check === false && p.pending_changes == null) {
      const badge = document.createElement("span");
      badge.className = "badge badge-muted";
      badge.textContent = t("수동");
      badge.title = t("켤 때 자동으로 확인하지 않습니다. 오른쪽 클릭 → 지금 확인");
      name.appendChild(badge);
    } else if (p.pending_changes == null && pendingChecking.has(p.path)) {
      const badge = document.createElement("span");
      badge.className = "badge badge-muted";
      badge.textContent = t("확인 중");
      badge.title = t("바뀐 파일을 확인하는 중입니다");
      name.appendChild(badge);
    } else if (p.pending_changes && p.pending_changes > 0) {
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.textContent = `●${p.pending_changes}`;
      badge.title = t("미반영 변경");
      name.appendChild(badge);
    }

    const meta = document.createElement("div");
    meta.className = "proj-meta";
    const last = p.last_snapshot_time ? `  ·  ${p.last_snapshot_time}` : "";
    meta.textContent = tn("{n}개 스냅샷{last}", { n: p.snapshot_count, last });

    const rank = scopeElement("div", "proj-rank", "");
    rank.append(scopeElement("span", "proj-rank-num", String(index + 1)));
    if (stage) {
      // 2026-12-08: The index column is narrow, so English uses a short name and shows the full name as title.
      const chip = scopeElement("span", `proj-stage stage-${stage}`, IS_EN ? STAGE_SHORT_EN[stage] || stageLabel(stage) : stageLabel(stage));
      chip.title = stageLabel(stage);
      rank.append(chip);
    }
    rank.title = t("끌어서 순서를 바꿀 수 있습니다");
    const body = scopeElement("div", "proj-body", "");
    body.appendChild(name);
    // Show the folder name separately only when display_name is set
    if (p.display_name && p.folder_name && p.display_name !== p.folder_name) {
      const folderLine = document.createElement("div");
      folderLine.className = "proj-meta";
      folderLine.textContent = t("폴더: {folder_name}", { folder_name: p.folder_name });
      body.appendChild(folderLine);
    }
    body.appendChild(meta);
    li.append(rank, body);
    li.addEventListener("pointerdown", (e) => startProjectDrag(e, p.path));
    li.addEventListener("click", () => {
      if (suppressProjectClick) return;
      showProject(p.path);
    });
    li.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      openProjectCtxMenu(e.clientX, e.clientY, p);
    });
    $projectList.appendChild(li);
  });
}

// ---- 2026-12-04: Drag to reorder projects ----

let projectDrag = null;
let suppressProjectClick = false;

function startProjectDrag(e, path) {
  suppressProjectClick = false;
  if (e.button !== 0 || state.projects.length < 2) return;
  projectDrag = { path, startY: e.clientY, active: false, target: null, rerender: false };
  document.addEventListener("pointermove", onProjectDragMove);
  document.addEventListener("pointerup", onProjectDragEnd);
  document.addEventListener("pointercancel", cancelProjectDrag);
}

function stopProjectDrag() {
  document.removeEventListener("pointermove", onProjectDragMove);
  document.removeEventListener("pointerup", onProjectDragEnd);
  document.removeEventListener("pointercancel", cancelProjectDrag);
  document.body.classList.remove("proj-dragging");
  for (const li of $projectList.querySelectorAll("li")) li.classList.remove("dragging", "drop-before", "drop-after");
  const drag = projectDrag;
  projectDrag = null;
  return drag;
}

function cancelProjectDrag() {
  const drag = stopProjectDrag();
  if (drag && drag.rerender) renderProjectList();
}

function onProjectDragMove(e) {
  const drag = projectDrag;
  if (!drag) return;
  if (!drag.active) {
    // 2026-12-04: Counts as a drag only after moving 6px or more. Less than that is a plain click.
    if (Math.abs(e.clientY - drag.startY) < 6) return;
    drag.active = true;
    document.body.classList.add("proj-dragging");
    const own = [...$projectList.querySelectorAll("li[data-path]")].find((li) => li.dataset.path === drag.path);
    if (own) own.classList.add("dragging");
  }
  e.preventDefault();
  const box = $projectList.getBoundingClientRect();
  if (e.clientY < box.top + 24) $projectList.scrollTop -= 12;
  else if (e.clientY > box.bottom - 24) $projectList.scrollTop += 12;
  const items = [...$projectList.querySelectorAll("li[data-path]")];
  let target = items.length;
  for (let i = 0; i < items.length; i++) {
    const r = items[i].getBoundingClientRect();
    if (e.clientY < r.top + r.height / 2) {
      target = i;
      break;
    }
  }
  drag.target = target;
  items.forEach((li, i) => {
    li.classList.toggle("drop-before", i === target);
    li.classList.toggle("drop-after", target === items.length && i === items.length - 1);
  });
}

async function onProjectDragEnd() {
  const drag = stopProjectDrag();
  if (!drag) return;
  if (!drag.active) return;
  // 2026-12-04: Keeps the click right after a drop from opening the project. Released on the next press.
  suppressProjectClick = true;
  const from = state.projects.findIndex((p) => p.path === drag.path);
  let to = drag.target;
  if (from < 0 || to == null) {
    if (drag.rerender) renderProjectList();
    return;
  }
  if (to > from) to -= 1;
  if (to === from) {
    if (drag.rerender) renderProjectList();
    return;
  }
  const before = state.projects;
  const next = [...before];
  const [moved] = next.splice(from, 1);
  next.splice(to, 0, moved);
  state.projects = next;
  renderProjectList();
  try {
    await invoke("reorder_projects", { paths: next.map((p) => p.path) });
  } catch (e) {
    state.projects = before;
    renderProjectList();
    toast(t("순서를 바꾸지 못했습니다: {e}", { e }), true);
    await refreshProjects();
  }
}

// ---- 2026-12-04: Project stage ----

const PROJECT_STAGES = [
  ["start", t("시작")], ["prototype", t("시제품")], ["develop", t("개발단계")],
  ["build", t("구축단계")], ["done", t("완료단계")], ["maintain", t("유지단계")],
];
// 2026-12-08: English stage names shown under the index in the left list.
const STAGE_SHORT_EN = { start: "Start", prototype: "Proto", develop: "Dev", build: "Build", done: "Done", maintain: "Maint" };
const projectStages = new Map();

function setProjectStages(stages) {
  projectStages.clear();
  for (const [path, stage] of Object.entries(stages)) projectStages.set(path, stage);
}

function stageLabel(stage) {
  const found = PROJECT_STAGES.find(([key]) => key === stage);
  return found ? found[1] : "";
}

async function changeProjectStage(project, stage) {
  try {
    await invoke("set_project_stage", { projectPath: project.path, stage });
    if (stage) projectStages.set(project.path, stage);
    else projectStages.delete(project.path);
    renderProjectList();
  } catch (e) {
    toast(t("단계를 바꾸지 못했습니다: {e}", { e }), true);
  }
}

/** Stage picker in the menu. Clicking applies immediately; clicking the current stage clears it. */
function stageChoiceRow(item) {
  const row = scopeElement("div", "ctx-stage-row", "");
  row.append(scopeElement("span", "ctx-swatch-label", t("단계")));
  const grid = scopeElement("div", "ctx-stage-grid", "");
  for (const [key, label] of PROJECT_STAGES) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = `ctx-stage-pick stage-${key}${item.current === key ? " current" : ""}`;
    btn.textContent = label;
    btn.title = item.current === key ? t("{label} (지금) · 다시 누르면 지웁니다", { label }) : label;
    btn.addEventListener("click", () => {
      closeCtxMenu();
      item.onPick(item.current === key ? null : key);
    });
    grid.append(btn);
  }
  row.append(grid);
  return row;
}

// ---- Context menu ----

function closeCtxMenu() {
  if (ctxMenuEl) {
    ctxMenuEl.remove();
    ctxMenuEl = null;
    document.removeEventListener("click", onCtxOutside, true);
    document.removeEventListener("contextmenu", onCtxOutside, true);
    window.removeEventListener("blur", closeCtxMenu);
    window.removeEventListener("resize", closeCtxMenu);
  }
}

function onCtxOutside(e) {
  if (!ctxMenuEl) return;
  if (ctxMenuEl.contains(e.target)) return;
  closeCtxMenu();
}

const projectChecking = new Set(); // projects currently being checked or deep-verified

function openProjectCtxMenu(x, y, project) {
  const usable = !project.link_missing;
  const auto = project.startup_check !== false;
  let checkBlocked = "";
  if (!usable) checkBlocked = t("보관소를 찾을 수 없습니다");
  else if (project.restore_pending) checkBlocked = t("중간에 멈춘 롤백을 먼저 처리하세요");
  else if (project.awaiting_baseline && project.snapshot_count > 0) checkBlocked = t("최초 확정한 뒤 사용할 수 있습니다");
  else if (projectChecking.has(project.path) || pendingInFlight.has(project.path)) checkBlocked = t("확인하는 중입니다");
  openMenu(x, y, [
    { label: t("별명 설정"), onClick: () => openRenameModal(project) },
    { label: t("별명 지우기"), disabled: !project.display_name, onClick: () => clearProjectDisplayName(project.path) },
    "-",
    { label: t("지금 확인"), disabled: Boolean(checkBlocked), title: checkBlocked || t("앱이 꺼져 있던 동안 바뀐 파일을 지금 확인합니다"), onClick: () => checkProjectNow(project, false) },
    { label: t("정밀 검사"), disabled: Boolean(checkBlocked), title: checkBlocked || t("저장해 둔 기록을 쓰지 않고 모든 파일을 다시 읽습니다"), onClick: () => checkProjectNow(project, true) },
    {
      label: auto ? t("켤 때 자동 확인 끄기") : t("켤 때 자동 확인 켜기"),
      disabled: !usable,
      title: t("끄면 앱을 켤 때 이 프로젝트는 확인하지 않습니다. 켜져 있는 동안의 실시간 감시는 그대로 합니다."),
      onClick: () => setProjectStartupCheck(project, !auto),
    },
    "-",
    { label: t("경로 복사"), onClick: () => copyText(displayPath(project.path)) },
    {
      label: t("원본소스 이관하기…"),
      disabled: !usable || project.restore_pending,
      title: !usable ? t("보관소를 찾을 수 없습니다") : project.restore_pending ? t("중간에 멈춘 롤백을 먼저 처리하세요") : t("원본 폴더를 다른 위치로 옮기고 그대로 이어서 백업합니다"),
      onClick: () => openSourceMove(project),
    },
    "-",
    { stages: true, current: projectStages.get(project.path) || null, onPick: (stage) => changeProjectStage(project, stage) },
    "-",
    {
      swatches: COLOR_CHOICES,
      current: colorOf(project.path).toLowerCase(),
      onPick: (color) => changeProjectColor(project, color),
    },
    { label: t("다른 색 고르기…"), color: colorOf(project.path), title: t("윈도우 색 선택 창에서 원하는 색을 고릅니다"), onClick: () => pickProjectColor(project) },
  ]);
}

async function checkProjectNow(project, precise) {
  if (precise && !confirm(
    t("{name}\n\n저장해 둔 기록을 쓰지 않고 모든 파일을 다시 읽어 확인합니다.\n", { name: project.name }) +
      t("파일이 많으면 오래 걸리며, 진행 상황은 작업 창에 표시됩니다. 계속할까요?")
  )) return;
  if (projectChecking.has(project.path)) return;
  projectChecking.add(project.path);
  try {
    const id = await invoke("check_project_now", { projectPath: project.path, precise });
    toast(id ? t("{name}: 바뀐 파일을 #{id}에 저장했습니다", { name: project.name, id }) : t("{name}: 바뀐 파일이 없습니다", { name: project.name }));
  } catch (e) {
    toast(precise ? t("정밀 검사 실패: {e}", { e }) : t("확인 실패: {e}", { e }), true);
  } finally {
    projectChecking.delete(project.path);
  }
  await refreshProjects({ only: [project.path] });
}

async function setProjectStartupCheck(project, enabled) {
  try {
    await invoke("set_project_startup_check", { projectPath: project.path, enabled });
    toast(enabled ? t("{name}: 켤 때 자동 확인", { name: project.name }) : t("{name}: 켤 때 확인하지 않음 (수동)", { name: project.name }));
  } catch (e) {
    toast(t("설정 실패: {e}", { e }), true);
  }
  await refreshProjects();
}

async function clearProjectDisplayName(projectPath) {
  try {
    await invoke("set_project_display_name", { projectPath, displayName: null });
    toast(t("별명 해제됨"));
    await refreshProjects();
  } catch (e) {
    toast(t("별명 해제 실패: {e}", { e }), true);
  }
}

// ---- Alias dialog ----

function openRenameModal(project) {
  renameModalState.open = true;
  renameModalState.projectPath = project.path;
  const current = project.display_name || project.folder_name || project.name || "";
  $renameInput.value = current;
  if (project.folder_name) {
    $renameFolderHint.textContent = t("폴더: {folder_name}", { folder_name: project.folder_name });
    $renameFolderHint.classList.remove("hidden");
  } else {
    $renameFolderHint.textContent = "";
    $renameFolderHint.classList.add("hidden");
  }
  $renameModal.classList.remove("hidden");
  $renameModal.setAttribute("aria-hidden", "false");
  setTimeout(() => {
    $renameInput.focus();
    $renameInput.select();
  }, 30);
}

function closeRenameModal() {
  if (!renameModalState.open) return;
  renameModalState.open = false;
  renameModalState.projectPath = null;
  $renameModal.classList.add("hidden");
  $renameModal.setAttribute("aria-hidden", "true");
}

async function saveRenameModal() {
  if (!renameModalState.projectPath) return;
  const raw = $renameInput.value.trim();
  const displayName = raw.length === 0 ? null : raw;
  try {
    await invoke("set_project_display_name", {
      projectPath: renameModalState.projectPath,
      displayName,
    });
    toast(displayName ? t("별명 저장됨") : t("별명 해제됨"));
    closeRenameModal();
    await refreshProjects();
  } catch (e) {
    toast(t("별명 저장 실패: {e}", { e }), true);
  }
}

async function selectProject(path) {
  state.selectedPath = path;
  const info = state.projects.find((p) => p.path === path);
  if (!info) return;
  $projName.textContent = info.name;
  skipI18n($projName);
  $projPath.textContent = displayPath(info.path);
  renderProjectPending(info);
  const $orphanBanner = document.getElementById("proj-orphan-banner");
  if (info.link_missing) {
    $orphanBanner.classList.remove("hidden");
  } else {
    $orphanBanner.classList.add("hidden");
  }
  renderBackupBanner();
  const awaiting = info.awaiting_baseline;
  document.getElementById("proj-baseline-banner").classList.toggle("hidden", !awaiting);
  document.getElementById("btn-scope").classList.toggle("hidden", awaiting || info.link_missing);
  const $snap = document.getElementById("btn-snap");
  $snap.disabled = awaiting && info.snapshot_count > 0;
  $snap.title = $snap.disabled ? t("최초 확정한 뒤 만들 수 있습니다") : "";
  renderProjectList();
  // When disconnected (link_missing), central storage lookups fail, so detail queries are skipped entirely.
  if (info.link_missing) {
    renderRestoreBanner(null);
    $historySnaps.innerHTML = `<p class="muted history-empty">${t("보관소를 찾을 수 없어 회차를 볼 수 없습니다.")}</p>`;
    $historyDetail.innerHTML = "";
    $btnUndoRestore.disabled = true;
    $btnRedoRestore.disabled = true;
    return;
  }
  await Promise.all([refreshSnapshots(), loadProjectDetail(path), refreshRestoreButtons()]);
  notifyMirrorWarning(path);
}

async function loadProjectDetail(path) {
  if (!path) return;
  const request = (projState.detailRequest = (projState.detailRequest || 0) + 1);
  try {
    // If the month is not set, use today
    if (projState.calYear == null || projState.calMonth == null) {
      const seed = calState.today ? parseYm(calState.today) : nowYm();
      projState.calYear = seed.year;
      projState.calMonth = seed.month;
    }

    if (!projState.cal) {
      $projDayBody.innerHTML = `<p class="muted">${t("불러오는 중…")}</p>`;
      $projMonthEvents.innerHTML = `<p class="muted">${t("불러오는 중…")}</p>`;
    }
    const [dates, events, cal] = await Promise.all([
      invoke("get_project_dates", { projectPath: path }),
      invoke("list_events", { projectPath: path }),
      invoke("get_project_calendar", {
        projectPath: path,
        year: projState.calYear,
        month: projState.calMonth,
      }),
    ]);
    if (request !== projState.detailRequest || state.selectedPath !== path) return;
    projState.dates = dates || null;
    projState.events = Array.isArray(events) ? events : [];
    projState.cal = cal || null;
    if (cal && cal.events_error && projState.eventsErrorShown !== path) {
      projState.eventsErrorShown = path;
      toast(t("일정 파일을 읽지 못해 일정은 비워 두고 보여줍니다: {events_error}", { events_error: cal.events_error }), true);
    }

    // Adjust state to the month returned by the server
    if (cal && typeof cal.year === "number" && typeof cal.month === "number") {
      projState.calYear = cal.year;
      projState.calMonth = cal.month;
    }

    // If no date is selected, use today; if today is not in this month, use the 1st
    if (!projState.selectedDate) {
      const today = (cal && cal.today) || calState.today || null;
      if (today && belongsToMonth(today, projState.calYear, projState.calMonth)) {
        projState.selectedDate = today;
      } else {
        projState.selectedDate = fmtDate(projState.calYear, projState.calMonth, 1);
      }
    } else if (!belongsToMonth(projState.selectedDate, projState.calYear, projState.calMonth)) {
      projState.selectedDate = fmtDate(projState.calYear, projState.calMonth, 1);
    }

    renderProjectHeader(projState.dates);
    renderProjectCalendar(projState.cal);
    renderDaySelected(projState.selectedDate);
    renderMonthEvents(projState.cal ? projState.cal.events_this_month || [] : []);
  } catch (e) {
    toast(t("프로젝트 상세 조회 실패: {e}", { e }), true);
  }
  if (projState.collect) await loadCollectDays(path);
}

// ---- Overview ----


function applyCollectMode() {
  const on = projState.collect;
  $projCollect.classList.toggle("hidden", !on);
  $projCalGridWrap.classList.toggle("hidden", on);
  $projCalMonthNav.classList.toggle("hidden", on);
  $projCalToday.classList.toggle("hidden", on);
  $projCalCollect.textContent = on ? t("달력으로") : t("모아보기");
  $projCalCollect.title = on ? t("달력으로 돌아갑니다") : t("회차나 메모가 있는 날짜만 모아 봅니다");
  $projCalCollect.classList.toggle("active", on);
}

async function toggleCollect() {
  projState.collect = !projState.collect;
  applyCollectMode();
  if (projState.collect && state.selectedPath) await loadCollectDays(state.selectedPath);
}

async function loadCollectDays(path) {
  const request = ++projState.collectRequest;
  if (!projState.collectDays || projState.collectDays.path !== path) {
    $projCollect.innerHTML = `<p class="muted">${t("불러오는 중입니다…")}</p>`;
  }
  try {
    const res = await invoke("get_snapshot_days", { projectPath: path });
    if (request !== projState.collectRequest || state.selectedPath !== path) return;
    projState.collectDays = { path, ...res };
    if (res.memo_error) toast(res.memo_error, true);
    renderCollect();
  } catch (e) {
    if (request !== projState.collectRequest) return;
    $projCollect.innerHTML = "";
    const p = document.createElement("p");
    p.className = "muted";
    p.textContent = t("날짜 목록을 불러오지 못했습니다: {e}", { e });
    $projCollect.appendChild(p);
  }
}

function renderCollect() {
  const data = projState.collectDays;
  $projCollect.innerHTML = "";
  if (!data) return;
  const days = Array.isArray(data.days) ? data.days : [];
  const head = document.createElement("div");
  head.className = "collect-head";
  const totalSnaps = days.reduce((n, d) => n + (d.snapshot_count || 0), 0);
  const snapDays = days.filter((d) => d.snapshot_count > 0).length;
  const memoDays = days.filter((d) => d.memo).length;
  head.textContent = memoDays
    ? t("회차가 있는 날 {snapDays}일 · 회차 {totalSnaps}개 · 메모 {memoDays}일", { snapDays, totalSnaps, memoDays })
    : t("회차가 있는 날 {snapDays}일 · 회차 {totalSnaps}개", { snapDays, totalSnaps });
  $projCollect.appendChild(head);
  if (days.length === 0) {
    const p = document.createElement("p");
    p.className = "muted";
    p.textContent = t("아직 회차나 메모가 있는 날짜가 없습니다.");
    $projCollect.appendChild(p);
    return;
  }
  // 2026-12-03: Cells like the calendar, 7 per row with no gaps. When the month changes, a full row holds the month name.
  const grid = document.createElement("div");
  grid.className = "cal-grid collect-grid";
  let monthKey = "";
  for (const d of days) {
    const { year, month } = parseYm(d.date);
    const key = `${year}-${month}`;
    if (key !== monthKey) {
      monthKey = key;
      const title = document.createElement("div");
      title.className = "collect-month";
      title.textContent = monthLabel(year, month);
      grid.appendChild(title);
    }
    grid.appendChild(buildCollectDay(d, data.today));
  }
  $projCollect.appendChild(grid);
}

function buildCollectDay(d, today) {
  const cell = document.createElement("div");
  cell.className = "cal-day collect-day";
  if (d.snapshot_count > 0) cell.classList.add("has-activity");
  if (d.date === today) cell.classList.add("today");
  if (d.date === projState.selectedDate) cell.classList.add("selected");
  const [y, m, day] = d.date.split("-").map((x) => parseInt(x, 10));
  const weekday = WEEKDAYS[new Date(y, m - 1, day).getDay()];
  const top = document.createElement("div");
  top.className = "collect-day-top";
  const num = document.createElement("span");
  num.className = "cal-day-num";
  num.textContent = String(day);
  const sub = document.createElement("span");
  sub.className = "collect-day-sub";
  sub.textContent = IS_EN ? `${MONTHS_EN[m - 1].slice(0, 3)} · ${weekday}` : `${m}월 · ${weekday}`;
  top.append(num, sub);
  cell.appendChild(top);
  if (d.memo) {
    const memo = document.createElement("span");
    memo.className = "cal-day-memo";
    skipI18n(memo);
    memo.textContent = d.memo.split(/\r?\n/)[0];
    cell.title = d.memo;
    cell.appendChild(memo);
  }
  if (d.snapshot_count > 0) {
    const badge = document.createElement("span");
    badge.className = `cal-day-badge lvl-${activityLevel(d.snapshot_count)} project-colored`;
    badge.style.background = colorOf(state.selectedPath);
    badge.textContent = String(d.snapshot_count);
    badge.title = tn("{n}개 스냅샷", { n: d.snapshot_count });
    cell.appendChild(badge);
  }
  cell.addEventListener("click", () => openCollectDay(d.date));
  return cell;
}

/** 2026-12-03: Clicking a date in the overview loads that month and shows that day's snapshots and notes below. */
async function openCollectDay(date) {
  const { year, month } = parseYm(date);
  projState.selectedDate = date;
  for (const el of $projCollect.querySelectorAll(".collect-day.selected")) el.classList.remove("selected");
  if (projState.calYear === year && projState.calMonth === month && projState.cal) {
    renderCollect();
    renderDaySelected(date);
    return;
  }
  projState.calYear = year;
  projState.calMonth = month;
  renderCollect();
  $projDayTitle.textContent = date;
  $projDayBody.innerHTML = `<p class="muted">${t("불러오는 중입니다…")}</p>`;
  if (state.selectedPath) await loadProjectDetail(state.selectedPath);
}

function parseYm(dateStr) {
  const [y, m] = String(dateStr).split("-").map((x) => parseInt(x, 10));
  return { year: y, month: m };
}

function nowYm() {
  const d = new Date();
  return { year: d.getFullYear(), month: d.getMonth() + 1 };
}

function belongsToMonth(dateStr, year, month) {
  if (!dateStr) return false;
  const [y, m] = String(dateStr).split("-").map((x) => parseInt(x, 10));
  return y === year && m === month;
}

function formatDDay(n) {
  if (n === null || n === undefined) return t("미설정");
  if (n === 0) return "D-Day";
  if (n > 0) return `D-${n}`;
  return t("D+{v} 지남", { v: -n });
}

function ddayClass(n) {
  if (n === null || n === undefined) return "dday-none";
  if (n < 0) return "dday-over";
  if (n === 0) return "dday-today";
  if (n <= 3) return "dday-warn";
  return "dday-safe";
}

function eventDotClass(n, status) {
  if (status === "done") return "ev-done";
  if (n === null || n === undefined) return "ev-safe";
  if (n < 0) return "ev-over";
  if (n <= 2) return "ev-warn";
  return "ev-safe";
}

function renderProjectHeader(dates) {
  const d = dates || {};
  const dday = d.d_day === undefined ? null : d.d_day;
  const today = d.today || calState.today || "";
  const maintStart = maintStartOf(d);
  const m = d.maintenance;
  // 2026-12-04: After the development end date, shows the current stage instead of D+.
  if (m && m.end && today > m.end) {
    $projDday.textContent = t("유지보수 마감");
    $projDday.className = "dday-badge dday-done";
  } else if (m && maintStart && today >= maintStart) {
    $projDday.textContent = t("유지보수 중");
    $projDday.className = "dday-badge dday-maint";
  } else if (d.end_date && today && today > d.end_date) {
    $projDday.textContent = t("개발 완료");
    $projDday.className = "dday-badge dday-done";
  } else {
    $projDday.textContent = formatDDay(dday);
    $projDday.className = `dday-badge ${ddayClass(dday)}`;
  }

  const lines = [];
  if (today) {
    const dev = devSummary(d, today);
    if (dev) lines.push(dev);
    const maint = maintSummary(d, today);
    if (maint) lines.push(maint);
  }
  const handovers = Array.isArray(d.handovers) ? d.handovers : [];
  const shown = handovers.slice(-3);
  for (const h of shown) lines.push(handoverText(h));
  $projRange.innerHTML = "";
  for (const line of lines) $projRange.append(scopeElement("span", "proj-range-line", line));
  if (handovers.length > shown.length) {
    const more = scopeElement("span", "proj-range-line", t("인수인계 외 {v}건 (일정 설정에서 모두 볼 수 있습니다)", { v: handovers.length - shown.length }));
    more.title = handovers.map(handoverText).join("\n");
    $projRange.append(more);
  }
  $projRange.classList.toggle("hidden", lines.length === 0);
}

function renderProjectCalendar(cal) {
  if (!cal) {
    $projCalTitle.textContent = "—";
    $projCalGrid.innerHTML = "";
    return;
  }
  const year = cal.year;
  const month = cal.month;
  $projCalTitle.textContent = monthLabel(year, month);

  const dim = daysInMonth(year, month);
  const firstCol = firstWeekdayIndex(year, month);

  let prevYear = year;
  let prevMonth = month - 1;
  if (prevMonth < 1) { prevMonth = 12; prevYear = year - 1; }
  const prevDim = daysInMonth(prevYear, prevMonth);

  let nextYear = year;
  let nextMonth = month + 1;
  if (nextMonth > 12) { nextMonth = 1; nextYear = year + 1; }

  const cells = [];
  for (let i = 0; i < firstCol; i++) {
    const day = prevDim - firstCol + 1 + i;
    cells.push({ date: fmtDate(prevYear, prevMonth, day), day, otherMonth: true });
  }
  for (let d = 1; d <= dim; d++) {
    cells.push({ date: fmtDate(year, month, d), day: d, otherMonth: false });
  }
  while (cells.length < 42) {
    const idx = cells.length - firstCol - dim + 1;
    cells.push({ date: fmtDate(nextYear, nextMonth, idx), day: idx, otherMonth: true });
  }

  const days = cal.days || {};
  const today = cal.today;
  const selected = projState.selectedDate;

  $projCalGrid.innerHTML = "";
  const frag = document.createDocumentFragment();
  for (const c of cells) {
    const cell = document.createElement("div");
    cell.className = "cal-day";
    if (c.otherMonth) cell.classList.add("other-month");
    if (c.date === today) cell.classList.add("today");
    if (c.date === selected && !c.otherMonth) cell.classList.add("selected");

    const dayNum = document.createElement("span");
    dayNum.className = "cal-day-num";
    dayNum.textContent = String(c.day);
    cell.appendChild(dayNum);

    if (!c.otherMonth) {
      const info = days[c.date];
      if (info) {
        if (info.snapshot_count > 0) {
          cell.classList.add("has-activity");
          const lvl = activityLevel(info.snapshot_count);
          const badge = document.createElement("span");
          badge.className = `cal-day-badge lvl-${lvl} project-colored`;
          badge.textContent = String(info.snapshot_count);
          badge.title = tn("{n}개 스냅샷", { n: info.snapshot_count });
          badge.style.background = colorOf(state.selectedPath);
          cell.appendChild(badge);
        }
        if (info.memo) {
          const memo = document.createElement("span");
          memo.className = "cal-day-memo";
          skipI18n(memo);
          memo.textContent = info.memo.split(/\r?\n/)[0];
          cell.title = info.memo;
          cell.appendChild(memo);
        }
        const events = Array.isArray(info.events) ? info.events : [];
        if (events.length > 0) {
          const dots = document.createElement("div");
          dots.className = "cal-day-dots";
          const maxDots = 6;
          for (let i = 0; i < Math.min(events.length, maxDots); i++) {
            const ev = events[i];
            const dot = document.createElement("span");
            dot.className = `event-dot ${eventDotClass(ev.d_day_from_today, ev.status)}`;
            dot.title = ev.title || "";
            dots.appendChild(dot);
          }
          if (events.length > maxDots) {
            const more = document.createElement("span");
            more.className = "muted";
            more.style.fontSize = "10px";
            more.textContent = `+${events.length - maxDots}`;
            dots.appendChild(more);
          }
          cell.appendChild(dots);
        }
      }
      cell.addEventListener("click", () => selectProjDate(c.date));
    }
    frag.appendChild(cell);
  }
  $projCalGrid.appendChild(frag);
}

function selectProjDate(date) {
  projState.selectedDate = date;
  if (projState.cal) renderProjectCalendar(projState.cal);
  renderDaySelected(date);
}

function renderDaySelected(date) {
  if (!date) {
    $projDayTitle.textContent = "—";
    $projDayBody.innerHTML = `<p class="muted">${t("날짜를 선택하세요.")}</p>`;
    return;
  }
  $projDayTitle.textContent = date;
  const cal = projState.cal;
  const info = cal && cal.days ? cal.days[date] : null;

  const snapshots = info && Array.isArray(info.snapshots) ? info.snapshots : [];
  const events = info && Array.isArray(info.events) ? info.events : [];
  const memoText = info && info.memo ? info.memo : "";

  const frag = document.createDocumentFragment();
  frag.appendChild(buildDayMemo(date, memoText));

  if (snapshots.length === 0 && events.length === 0) {
    const p = document.createElement("p");
    p.className = "muted";
    p.textContent = t("이 날짜에 회차와 일정이 없습니다.");
    frag.appendChild(p);
    $projDayBody.innerHTML = "";
    $projDayBody.appendChild(frag);
    return;
  }

  if (events.length > 0) {
    const h = document.createElement("div");
    h.className = "day-section-title";
    h.textContent = t("일정 ({n})", { n: events.length });
    frag.appendChild(h);

    const list = document.createElement("div");
    list.className = "event-list";
    for (const ev of events) {
      list.appendChild(buildEventRow(ev));
    }
    frag.appendChild(list);
  }

  if (snapshots.length > 0) {
    const det = document.createElement("details");
    det.className = "day-snap-details";
    det.open = true;
    const sum = document.createElement("summary");
    sum.textContent = t("스냅샷 ({n})", { n: snapshots.length });
    det.appendChild(sum);

    const list = document.createElement("div");
    list.className = "day-snap-list";
    for (const s of snapshots) {
      const row = document.createElement("div");
      row.className = "day-snap-row";
      const time = extractTime(s.time);
      const changes = formatChangesInline(s);
      row.title = t("눌러서 바뀐 파일 보기");
      row.addEventListener("click", () => openHistory(s.id));
      row.innerHTML = `
        <span class="day-snap-time">${escapeHtml(time)}</span>
        <span class="day-snap-note" data-i18n-skip>${s.note ? escapeHtml(noteText(s.note)) : '<span class="muted">—</span>'}</span>
        <span class="day-snap-changes">${changes}</span>
        <span class="day-snap-files">${tn("{n}개 파일", { n: s.file_count || 0 })}</span>
      `;
      list.appendChild(row);
    }
    det.appendChild(list);
    frag.appendChild(det);
  }

  $projDayBody.innerHTML = "";
  $projDayBody.appendChild(frag);
}

/** 2026-12-03: Date note field. Notes are inserted only via textContent to prevent XSS. */
function buildDayMemo(date, text) {
  const box = document.createElement("div");
  box.className = "day-memo" + (text ? "" : " no-memo");
  const head = document.createElement("div");
  head.className = "day-memo-head";
  const title = document.createElement("span");
  title.className = "day-section-title";
  title.textContent = t("메모");
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "ghost-sm";
  btn.textContent = text ? t("고치기") : t("메모 쓰기");
  btn.addEventListener("click", () => openNoteModal({ kind: "day", date, text }));
  head.append(title, btn);
  box.appendChild(head);
  if (text) {
    const body = document.createElement("div");
    body.className = "day-memo-text";
    skipI18n(body);
    body.textContent = text;
    body.title = t("눌러서 고치기");
    body.addEventListener("click", () => openNoteModal({ kind: "day", date, text }));
    box.appendChild(body);
  }
  return box;
}

function renderMonthEvents(events) {
  $projMonthEvents.innerHTML = "";
  if (!Array.isArray(events) || events.length === 0) {
    $projMonthEvents.innerHTML = `<p class="muted">${t("이번 달 등록된 일정이 없습니다.")}</p>`;
    return;
  }
  // due_date ascending (null last)
  const sorted = events.slice().sort((a, b) => {
    const ad = a.due_date || "9999-99-99";
    const bd = b.due_date || "9999-99-99";
    if (ad === bd) return (a.id || 0) - (b.id || 0);
    return ad < bd ? -1 : 1;
  });
  const frag = document.createDocumentFragment();
  for (const ev of sorted) {
    frag.appendChild(buildEventRow(ev, true));
  }
  $projMonthEvents.appendChild(frag);
}

function buildEventRow(ev, withDate) {
  const row = document.createElement("div");
  row.className = "event-row";
  if (ev.status === "done") row.classList.add("ev-status-done");

  const date = document.createElement("span");
  date.className = "ev-date";
  if (withDate) {
    if (ev.due_date) {
      date.textContent = ev.due_date;
    } else {
      date.textContent = t("미정");
      date.classList.add("ev-date-pending");
    }
  }

  const dday = document.createElement("span");
  const n = ev.d_day;
  dday.className = `ev-dday ${ddayClass(n)}`;
  dday.textContent = ev.due_date ? formatDDay(n) : t("미정");

  const title = document.createElement("span");
  title.className = "ev-title";
  if (ev.title) skipI18n(title);
  title.textContent = ev.title || t("(제목 없음)");
  if (ev.description) title.title = ev.description;

  const status = document.createElement("span");
  status.className = "ev-status";
  status.textContent = ev.status || "open";

  row.appendChild(date);
  row.appendChild(dday);
  row.appendChild(title);
  row.appendChild(status);
  row.addEventListener("click", () => openEventModal(ev));
  return row;
}

// ---- Event dialog ----

async function openEventModal(eventOrNull) {
  eventModalState.open = true;
  if (eventOrNull && eventOrNull.id != null) {
    eventModalState.editingId = eventOrNull.id;
    $eventModalTitle.textContent = t("일정 수정");
    $eventTitle.value = eventOrNull.title || "";
    $eventDue.value = eventOrNull.due_date || "";
    $eventDueNone.checked = !eventOrNull.due_date;
    applyDueNoneState();
    $eventDesc.value = eventOrNull.description || "";
    $eventStatusRow.classList.remove("hidden");
    const status = eventOrNull.status || "open";
    for (const radio of document.getElementsByName("event-status")) {
      radio.checked = radio.value === status;
    }
    $btnEventDelete.classList.remove("hidden");
  } else {
    eventModalState.editingId = null;
    $eventModalTitle.textContent = t("일정 추가");
    $eventTitle.value = "";
    const today = await ensureToday();
    $eventDue.value = today || "";
    $eventDueNone.checked = false;
    applyDueNoneState();
    $eventDesc.value = "";
    $eventStatusRow.classList.add("hidden");
    $btnEventDelete.classList.add("hidden");
  }
  $eventModal.classList.remove("hidden");
  $eventModal.setAttribute("aria-hidden", "false");
  setTimeout(() => $eventTitle.focus(), 30);
}

// Gets the server's today date string (YYYY-MM-DD). Falls back to local on failure.
async function ensureToday() {
  if (calState.today) return calState.today;
  try {
    const n = await invoke("now");
    if (n && n.date) {
      calState.today = n.date;
      return n.date;
    }
  } catch (_) {
    // noop
  }
  const d = new Date();
  const fallback = fmtDate(d.getFullYear(), d.getMonth() + 1, d.getDate());
  calState.today = fallback;
  return fallback;
}

function closeEventModal() {
  if (!eventModalState.open) return;
  eventModalState.open = false;
  eventModalState.editingId = null;
  $eventModal.classList.add("hidden");
  $eventModal.setAttribute("aria-hidden", "true");
}

async function saveEventModal() {
  if (eventModalState.saving) return;
  eventModalState.saving = true;
  try {
    await saveEventModalOnce();
  } finally {
    eventModalState.saving = false;
  }
}

async function saveEventModalOnce() {
  if (!state.selectedPath) return;
  const title = $eventTitle.value.trim();
  if (!title) {
    toast(t("제목을 입력하세요."), true);
    $eventTitle.focus();
    return;
  }
  const due = $eventDueNone.checked ? null : ($eventDue.value || null);
  const desc = $eventDesc.value.trim() || null;

  try {
    if (eventModalState.editingId != null) {
      let status = null;
      for (const radio of document.getElementsByName("event-status")) {
        if (radio.checked) { status = radio.value; break; }
      }
      const patch = {
        title,
        dueDate: due,
        description: desc,
      };
      if (status) patch.status = status;
      await invoke("update_event", {
        projectPath: state.selectedPath,
        eventId: eventModalState.editingId,
        patch,
      });
      toast(t("일정 수정됨"));
    } else {
      await invoke("add_event", {
        projectPath: state.selectedPath,
        title,
        dueDate: due,
        description: desc,
      });
      toast(t("일정 추가됨"));
    }
    closeEventModal();
    await loadProjectDetail(state.selectedPath);
  } catch (e) {
    toast(t("일정 저장 실패: {e}", { e }), true);
  }
}

async function deleteEventModal() {
  if (!state.selectedPath || eventModalState.editingId == null) return;
  if (!confirm(t("이 일정을 삭제합니다. 계속할까요?"))) return;
  try {
    await invoke("delete_event", {
      projectPath: state.selectedPath,
      eventId: eventModalState.editingId,
    });
    toast(t("일정 삭제됨"));
    closeEventModal();
    await loadProjectDetail(state.selectedPath);
  } catch (e) {
    toast(t("일정 삭제 실패: {e}", { e }), true);
  }
}

// ---- Date settings dialog ----

async function openDatesModal() {
  datesModalState.open = true;
  const d = projState.dates || {};
  const today = await ensureToday();
  $datesStart.value = d.start_date || today || "";
  $datesEnd.value = d.end_date || today || "";
  $datesStartNone.checked = !d.start_date;
  $datesEndNone.checked = !d.end_date;
  applyDatesNoneState();
  const m = d.maintenance || null;
  $maintOn.checked = Boolean(m);
  document.querySelector(`input[name="maint-start-mode"][value="${m && m.start ? "date" : "dev"}"]`).checked = true;
  document.querySelector(`input[name="maint-end-mode"][value="${m && m.end ? "date" : "now"}"]`).checked = true;
  $maintStart.value = (m && m.start) || maintStartOf({ ...d, maintenance: {} }) || today || "";
  $maintEnd.value = (m && m.end) || today || "";
  $handoverList.innerHTML = "";
  for (const h of d.handovers || []) addHandoverRow(h);
  refreshDatesModalSummary();
  $datesModal.classList.remove("hidden");
  $datesModal.setAttribute("aria-hidden", "false");
  setTimeout(() => $datesStart.focus(), 30);
}

function closeDatesModal() {
  if (!datesModalState.open) return;
  datesModalState.open = false;
  $datesModal.classList.add("hidden");
  $datesModal.setAttribute("aria-hidden", "true");
}

async function saveDatesModal() {
  if (!state.selectedPath) return;
  const form = datesFromModal();
  const start = form.start_date;
  const end = form.end_date;
  if (start && end && start > end) {
    toast(t("시작일이 종료일보다 늦습니다."), true);
    return;
  }
  const m = form.maintenance;
  if (m) {
    const mStart = maintStartOf({ ...form, maintenance: m });
    if (m.end && mStart && mStart > m.end) {
      toast(t("유지보수 마감일이 시작일보다 빠릅니다."), true);
      return;
    }
  }
  try {
    await invoke("set_project_dates", {
      projectPath: state.selectedPath,
      startDate: start,
      endDate: end,
      maintenance: m,
      handovers: form.handovers,
    });
    toast(t("일정 설정됨"));
    closeDatesModal();
    await loadProjectDetail(state.selectedPath);
  } catch (e) {
    toast(t("일정 설정 실패: {e}", { e }), true);
  }
}

async function projCalPrev() {
  projState.calMonth -= 1;
  if (projState.calMonth < 1) {
    projState.calMonth = 12;
    projState.calYear -= 1;
  }
  projState.selectedDate = null;
  if (state.selectedPath) await loadProjectDetail(state.selectedPath);
}

async function projCalNext() {
  projState.calMonth += 1;
  if (projState.calMonth > 12) {
    projState.calMonth = 1;
    projState.calYear += 1;
  }
  projState.selectedDate = null;
  if (state.selectedPath) await loadProjectDetail(state.selectedPath);
}

async function projCalToday() {
  const seed = calState.today ? parseYm(calState.today) : nowYm();
  projState.calYear = seed.year;
  projState.calMonth = seed.month;
  projState.selectedDate = calState.today || fmtDate(seed.year, seed.month, 1);
  if (state.selectedPath) await loadProjectDetail(state.selectedPath);
}

function resetProjState() {
  projState.dates = null;
  projState.events = [];
  projState.calYear = null;
  projState.calMonth = null;
  projState.cal = null;
  projState.selectedDate = null;
}

function showHome() {
  state.view = "home";
  state.selectedPath = null;
  $calendarView.classList.remove("hidden");
  $projectView.classList.add("hidden");
  $navHome.classList.add("active");
  renderProjectList();
}

async function showProject(path) {
  const switching = state.selectedPath !== path;
  state.view = "project";
  $calendarView.classList.add("hidden");
  $projectView.classList.remove("hidden");
  $navHome.classList.remove("active");
  if (switching) resetProjState();
  await selectProject(path);
}

// ---- Snapshot screen: snapshot list on the left, changed files on the right ----

const $tabCalendar = document.getElementById("tab-calendar");
const $tabHistory = document.getElementById("tab-history");
const $tabHistoryCount = document.getElementById("tab-history-count");
const $historyView = document.getElementById("history-view");
const $historySnaps = document.getElementById("history-snaps");
const $historyDetail = document.getElementById("history-detail");

const HISTORY_GROUP_ROWS = 300; // rows shown initially per folder
const HISTORY_OPEN_LIMIT = 400; // folders are collapsed when there are more changed items than this
const CHANGE_KINDS = {
  created: { label: tc("추가", "change"), mark: "+" },
  modified: { label: tc("수정", "change"), mark: "~" },
  deleted: { label: tc("삭제", "change"), mark: "-" },
};
const ICONS = {
  chevron: '<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M6 4l4 4-4 4" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  folder: '<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1.75 4.25a1 1 0 0 1 1-1h3.3l1.5 1.6h5.7a1 1 0 0 1 1 1v6.4a1 1 0 0 1-1 1H2.75a1 1 0 0 1-1-1z" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/></svg>',
  file: '<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3.75 1.75h5.5l3 3v9.5h-8.5z M9.25 1.75v3h3" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/></svg>',
};

// The viewed snapshot, base, filter and collapsed folders are kept when an automatic snapshot redraws the list.
const historyState = {
  tab: "calendar",
  path: null,
  snaps: [],
  selected: null,
  base: null,
  filter: "all",
  search: "",
  collapsed: new Map(), // folder → collapsed or not
  more: new Set(), // folders expanded without the row limit
  onlyMarked: false, // show only important-marked items
  found: null,
  listRequest: 0,
  compareRequest: 0,
};

function showProjectTab(tab) {
  historyState.tab = tab;
  const history = tab === "history";
  $tabCalendar.classList.toggle("active", !history);
  $tabHistory.classList.toggle("active", history);
  $tabCalendar.setAttribute("aria-selected", String(!history));
  $tabHistory.setAttribute("aria-selected", String(history));
  document.getElementById("project-calendar-view").classList.toggle("hidden", history);
  $historyView.classList.toggle("hidden", !history);
  if (history && historyState.selected !== null && !historyState.found) loadComparison();
}

$tabCalendar.addEventListener("click", () => showProjectTab("calendar"));
$tabHistory.addEventListener("click", () => showProjectTab("history"));

/** Used to open a specific snapshot directly from elsewhere, such as the calendar. */
function openHistory(id) {
  historyState.selected = id;
  historyState.base = null;
  historyState.found = null;
  showProjectTab("history");
  renderSnapList();
  loadComparison();
}

function dayLabel(timestamp) {
  const day = timestamp.slice(0, 10);
  const today = calState.today || new Date().toISOString().slice(0, 10);
  const yesterday = new Date(`${today}T00:00:00`);
  yesterday.setDate(yesterday.getDate() - 1);
  const y = `${yesterday.getFullYear()}-${pad2(yesterday.getMonth() + 1)}-${pad2(yesterday.getDate())}`;
  if (day === today) return t("오늘");
  if (day === y) return t("어제");
  return day;
}

async function refreshSnapshots() {
  if (!state.selectedPath) return;
  const request = ++historyState.listRequest;
  const projectPath = state.selectedPath;
  if (historyState.path !== projectPath) {
    Object.assign(historyState, {
      path: projectPath, snaps: [], selected: null, base: null, found: null,
      filter: "all", search: "", collapsed: new Map(), more: new Set(), onlyMarked: false,
    });
    $historySnaps.innerHTML = `<p class="muted history-empty">${t("회차 목록을 불러오는 중입니다…")}</p>`;
    $historyDetail.innerHTML = "";
    $tabHistoryCount.textContent = "";
  }
  loadAnnotations();
  try {
    const snaps = await invoke("list_snapshots", { projectPath });
    if (request !== historyState.listRequest) return;
    historyState.snaps = snaps;
    const valid = snaps.filter((s) => !s.damaged);
    $tabHistoryCount.textContent = snaps.length > 0 ? String(snaps.length) : "";
    // If the viewed snapshot was deleted, show the most recent one.
    const keep = valid.some((s) => s.id === historyState.selected);
    if (!keep) {
      historyState.selected = valid.length > 0 ? valid[0].id : null;
      historyState.base = null;
      historyState.found = null;
    } else if (historyState.base !== null && !valid.some((s) => s.id === historyState.base)) {
      historyState.base = null;
      historyState.found = null;
    }
    renderSnapList();
    if (historyState.tab === "history") {
      if (historyState.selected === null) renderHistoryEmpty();
      else if (!historyState.found) loadComparison();
    }
  } catch (e) {
    if (request === historyState.listRequest) {
      $historySnaps.replaceChildren(scopeElement("p", "scope-missing history-empty", t("회차 목록을 불러오지 못했습니다: {e}", { e })));
    }
  }
}

function renderHistoryEmpty() {
  $historyDetail.innerHTML =
    `<div class="history-placeholder">${t("아직 회차가 없습니다. 파일을 저장하면 자동으로 회차가 쌓입니다.")}</div>`;
}

function snapChips(s) {
  const chips = [];
  if (s.is_base) chips.push(["base", t("기준")]);
  if (s.created) chips.push(["created", `+${s.created}`]);
  if (s.modified) chips.push(["modified", `~${s.modified}`]);
  if (s.deleted) chips.push(["deleted", `-${s.deleted}`]);
  if (s.folders) chips.push(["folder", t("폴더 {folders}", { folders: s.folders })]);
  if (chips.length === 0) chips.push(["none", t("변경 없음")]);
  return chips;
}

function renderSnapList() {
  const { snaps, selected } = historyState;
  if (snaps.length === 0) {
    $historySnaps.innerHTML = `<p class="muted history-empty">${t("회차가 없습니다.")}</p>`;
    return;
  }
  const parts = [];
  let lastDay = null;
  for (const s of snaps) {
    const day = s.damaged ? lastDay : dayLabel(s.timestamp);
    if (day !== lastDay && day) {
      parts.push(scopeElement("div", "snap-day", day));
      lastDay = day;
    }
    const card = document.createElement("button");
    card.type = "button";
    card.className = `snap-card${s.id === selected ? " selected" : ""}${s.damaged ? " damaged" : ""}`;
    card.dataset.id = s.id;
    const head = scopeElement("div", "snap-card-head", "");
    head.append(
      scopeElement("span", "snap-card-id", `#${s.id}`),
      scopeElement("span", "snap-card-time", s.damaged ? "" : s.timestamp.slice(11, 16))
    );
    card.append(head);
    if (s.damaged) {
      card.disabled = true;
      card.title = s.damaged;
      card.append(scopeElement("div", "snap-card-note", t("손상된 회차 · 다른 회차는 사용할 수 있습니다")));
    } else {
      card.append(skipI18n(scopeElement("div", "snap-card-note", noteText(s.note))));
      const memo = annot.path === historyState.path ? annot.snapshots[s.id] : null;
      if (memo) {
        const line = scopeElement("div", "snap-card-memo", "");
        line.innerHTML = ANNOT_ICONS.note;
        line.append(skipI18n(scopeElement("span", "", memo.text)));
        line.title = memo.text;
        card.append(line);
        card.classList.add("has-memo");
      }
      card.addEventListener("contextmenu", (e) => openSnapMenu(e, s));
      const chips = scopeElement("div", "snap-card-chips", "");
      for (const [kind, text] of snapChips(s)) chips.append(scopeElement("span", `chip chip-${kind}`, text));
      card.append(chips);
      card.addEventListener("click", () => {
        if (historyState.selected === s.id) return;
        Object.assign(historyState, { selected: s.id, base: null, found: null, more: new Set() });
        renderSnapList();
        loadComparison();
      });
    }
    parts.push(card);
  }
  $historySnaps.replaceChildren(...parts);
}

async function loadComparison() {
  const { selected, base, path } = historyState;
  if (selected === null || !path) return;
  const request = ++historyState.compareRequest;
  $historyDetail.innerHTML = `<div class="history-placeholder">${t("비교표를 만드는 중입니다…")}</div>`;
  try {
    const found = await invoke("compare_snapshots", { projectPath: path, snapshotId: selected, baseId: base });
    if (request !== historyState.compareRequest) return;
    historyState.found = found;
    renderHistoryDetail();
  } catch (e) {
    if (request !== historyState.compareRequest) return;
    $historyDetail.replaceChildren(scopeElement("div", "history-placeholder scope-missing", t("비교하지 못했습니다: {e}", { e })));
  }
}

function statTile(kind, label, count, detail) {
  const tile = scopeElement("div", `stat-tile stat-${kind}`, "");
  tile.append(
    scopeElement("div", "stat-label", label),
    scopeElement("div", "stat-value", count),
    scopeElement("div", "stat-detail", detail)
  );
  return tile;
}

function actionButton(text, className, onClick, title = "") {
  const button = scopeElement("button", className, text);
  button.type = "button";
  if (title) button.title = title;
  button.addEventListener("click", onClick);
  return button;
}

function renderHistoryDetail() {
  const found = historyState.found;
  const snap = historyState.snaps.find((s) => s.id === found.snapshot_id);
  const parts = [];

  // Header: snapshot, comparison base, actions for this snapshot
  const head = scopeElement("div", "history-head", "");
  const title = scopeElement("div", "history-title", "");
  title.append(scopeElement("span", "history-id", `#${found.snapshot_id}`));
  if (snap) title.append(scopeElement("span", "history-when", snap.timestamp));
  if (snap && snap.note) title.append(skipI18n(scopeElement("span", "history-note", noteText(snap.note))));
  const memo = annot.path === historyState.path ? annot.snapshots[found.snapshot_id] : null;
  const memoButton = actionButton(memo ? memo.text : t("회차 메모 달기"), `history-memo${memo ? " has-memo" : ""}`, () => openNoteModal({ kind: "snapshot", id: found.snapshot_id }), memo ? t("회차 메모 고치기") : t("이 회차를 찾기 쉽게 메모를 남깁니다"));
  if (memo) skipI18n(memoButton);
  const compare = scopeElement("div", "history-compare", "");
  if (found.base_id === null) {
    compare.append(scopeElement("span", "muted", t("가장 오래된 회차라 모든 파일을 추가로 표시합니다")));
  } else {
    const select = document.createElement("select");
    select.setAttribute("aria-label", t("비교할 회차"));
    for (const s of historyState.snaps) {
      if (s.damaged || s.id >= found.snapshot_id) continue;
      const option = new Option(`#${s.id} · ${s.timestamp.slice(5, 16)}`, s.id);
      option.selected = s.id === found.base_id;
      select.append(option);
    }
    select.addEventListener("change", () => {
      historyState.base = Number(select.value);
      historyState.found = null;
      loadComparison();
    });
    compare.append(scopeElement("span", "muted", t("비교 기준")), select);
  }
  const actions = scopeElement("div", "history-actions", "");
  const id = found.snapshot_id;
  actions.append(
    actionButton(t("이 회차로 롤백"), "ghost-sm", () => openRollbackModal(id), t("현재 폴더를 이 회차 상태로 되돌립니다. 실행 전에 확인합니다.")),
    actionButton(t("빈 폴더에 조립"), "ghost-sm", () => openAssemble({ project: state.selectedPath }, $projName.textContent, id), t("현재 폴더는 그대로 두고 다른 빈 폴더에 이 회차를 만듭니다.")),
    actionButton(t("회차 삭제"), "ghost-sm", () => openStorage(id))
  );
  head.append(title, compare, actions);
  parts.push(head);
  parts.push(memoButton);

  // Summary counts
  const files = found.changes.filter((c) => !c.is_folder);
  const sum = (list, key) => list.reduce((total, c) => total + (c[key] || 0), 0);
  const byKind = (kind) => files.filter((c) => c.kind === kind);
  const created = byKind("created");
  const modified = byKind("modified");
  const deleted = byKind("deleted");
  const folders = found.changes.length - files.length;
  const tiles = scopeElement("div", "stat-tiles", "");
  tiles.append(
    statTile("created", tc("추가", "change"), created.length.toLocaleString(), formatBytes(sum(created, "after_size"))),
    statTile("modified", tc("수정", "change"), modified.length.toLocaleString(), `${formatBytes(sum(modified, "before_size"))} → ${formatBytes(sum(modified, "after_size"))}`),
    statTile("deleted", tc("삭제", "change"), deleted.length.toLocaleString(), formatBytes(sum(deleted, "before_size"))),
    statTile("stored", t("새로 저장한 내용"), formatBytes(found.new_bytes), folders > 0 ? t("폴더 변경 {folders}개", { folders }) : t("같은 내용은 한 번만 저장"))
  );
  parts.push(tiles);

  if (found.changes.length === 0) {
    parts.push(scopeElement("div", "history-placeholder", t("비교한 회차와 달라진 파일이 없습니다.")));
    $historyDetail.replaceChildren(...parts);
    return;
  }

  // Filter and search. Moving to a snapshot without files of the chosen kind hides that button, so reset to all.
  if (historyState.filter !== "all" && !found.changes.some((c) => c.kind === historyState.filter)) {
    historyState.filter = "all";
  }
  const toolbar = scopeElement("div", "history-toolbar", "");
  const filters = scopeElement("div", "history-filters", "");
  for (const [key, label] of [["all", t("전체")], ["created", tc("추가", "change")], ["modified", tc("수정", "change")], ["deleted", tc("삭제", "change")]]) {
    const count = key === "all" ? found.changes.length : found.changes.filter((c) => c.kind === key).length;
    if (count === 0 && key !== "all") continue;
    const button = actionButton(`${label} ${count.toLocaleString()}`, `filter-pill${historyState.filter === key ? " active" : ""}${key === "all" ? "" : ` pill-${key}`}`, () => {
      historyState.filter = key;
      renderHistoryDetail();
    });
    filters.append(button);
  }
  const markedCount = found.changes.filter((c) => isMarked(c.path, c.is_folder)).length;
  if (markedCount === 0) historyState.onlyMarked = false;
  if (markedCount > 0) {
    const pill = actionButton(t("중요 {markedCount}", { markedCount: markedCount.toLocaleString() }), `filter-pill pill-marked${historyState.onlyMarked ? " active" : ""}`, () => {
      historyState.onlyMarked = !historyState.onlyMarked;
      renderHistoryDetail();
    }, t("중요 표시된 항목만 봅니다"));
    filters.append(pill);
  }
  const search = document.createElement("input");
  search.type = "search";
  search.className = "history-search";
  search.placeholder = t("파일 이름 검색");
  search.value = historyState.search;
  search.addEventListener("input", () => {
    historyState.search = search.value;
    renderChangeGroups();
  });
  toolbar.append(filters, search);
  parts.push(toolbar);

  const groups = scopeElement("div", "change-groups", "");
  groups.id = "change-groups";
  parts.push(groups);
  $historyDetail.replaceChildren(...parts);
  renderChangeGroups();
}

function parentOf(path) {
  const i = path.lastIndexOf("/");
  return i < 0 ? "" : path.slice(0, i);
}

function sizeBar(size, max) {
  const bar = scopeElement("span", "size-bar", "");
  const fill = scopeElement("span", "size-bar-fill", "");
  const ratio = size > 0 && max > 0 ? Math.log(size + 1) / Math.log(max + 1) : 0;
  fill.style.width = `${Math.max(4, Math.round(ratio * 100))}%`;
  bar.append(fill);
  return bar;
}

function renderChangeGroups() {
  const $groups = document.getElementById("change-groups");
  if (!$groups) return;
  const { found, filter } = historyState;
  const text = historyState.search.trim().replaceAll("\\", "/").toLowerCase();
  const visible = found.changes.filter(
    (c) =>
      (filter === "all" || c.kind === filter) &&
      c.path.toLowerCase().includes(text) &&
      (!historyState.onlyMarked || isMarked(c.path, c.is_folder))
  );
  if (visible.length === 0) {
    $groups.replaceChildren(scopeElement("div", "history-placeholder", t("조건에 맞는 파일이 없습니다.")));
    return;
  }
  const byFolder = new Map();
  for (const change of visible) {
    const folder = parentOf(change.path);
    if (!byFolder.has(folder)) byFolder.set(folder, []);
    byFolder.get(folder).push(change);
  }
  const maxSize = Math.max(1, ...visible.map((c) => Math.max(c.before_size || 0, c.after_size || 0)));
  const openByDefault = visible.length <= HISTORY_OPEN_LIMIT;
  const parts = [];
  for (const folder of [...byFolder.keys()].sort()) {
    const changes = byFolder.get(folder);
    const collapsed = historyState.collapsed.has(folder) ? historyState.collapsed.get(folder) : !openByDefault;
    const group = scopeElement("section", `change-group${collapsed ? " collapsed" : ""}`, "");
    const header = document.createElement("button");
    header.type = "button";
    header.className = "change-group-head";
    header.setAttribute("aria-expanded", String(!collapsed));
    header.innerHTML = `<span class="icon chevron">${ICONS.chevron}</span><span class="icon folder">${ICONS.folder}</span>`;
    header.append(folder ? skipI18n(scopeElement("span", "change-group-path", folder)) : scopeElement("span", "change-group-path", t("(최상위 폴더)")));
    if (folder) {
      header.append(...annotationBadges(folder, true));
      const suggestion = suggestionFor(folder, true);
      if (suggestion) header.append(suggestionChip(suggestion));
    }
    header.addEventListener("contextmenu", (e) => openGroupMenu(e, folder));
    const counts = scopeElement("span", "change-group-counts", "");
    for (const kind of ["created", "modified", "deleted"]) {
      const n = changes.filter((c) => c.kind === kind).length;
      if (n > 0) counts.append(scopeElement("span", `chip chip-${kind}`, `${CHANGE_KINDS[kind].mark}${n}`));
    }
    header.append(counts);
    header.addEventListener("click", () => {
      historyState.collapsed.set(folder, !collapsed);
      renderChangeGroups();
    });
    group.append(header);
    if (!collapsed) {
      const limit = historyState.more.has(folder) ? changes.length : HISTORY_GROUP_ROWS;
      for (const change of changes.slice(0, limit)) group.append(buildChangeItem(change, maxSize));
      if (changes.length > limit) {
        const more = actionButton(t("나머지 {v}개 더 보기", { v: (changes.length - limit).toLocaleString() }), "change-more", () => {
          historyState.more.add(folder);
          renderChangeGroups();
        });
        group.append(more);
      }
    }
    parts.push(group);
  }
  $groups.replaceChildren(...parts);
}

// Files that cannot be compared line by line. Documents, images, archives and executables are not text.
const NO_COMPARE_EXT = new Set([
  "xlsx", "xls", "xlsm", "xlsb", "pptx", "ppt", "docx", "doc", "hwp", "hwpx", "pdf", "odt", "ods", "odp",
  "png", "jpg", "jpeg", "gif", "bmp", "ico", "webp", "tif", "tiff", "psd", "ai",
  "zip", "7z", "rar", "gz", "tar", "jar", "war", "ear",
  "exe", "dll", "so", "class", "pyc", "obj", "lib", "pdb", "bin", "dat", "db", "sqlite", "mdb", "accdb",
  "mp3", "mp4", "avi", "mov", "wav", "wmv", "mkv", "ttf", "otf", "woff", "woff2", "eot",
]);

// 2026-12-10: Formats extracted from a snapshot and opened with the associated program. Kept in sync with the server-side list.
const OPEN_EXT = new Set([
  "xlsx", "xls", "xlsm", "xlsb", "csv", "pptx", "ppt", "pptm", "docx", "doc", "docm", "rtf",
  "hwp", "hwpx", "pdf", "odt", "ods", "odp", "txt", "png", "jpg", "jpeg", "gif", "bmp", "webp",
  "tif", "tiff",
]);

function canOpenFile(path) {
  const name = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  const dot = name.lastIndexOf(".");
  return dot >= 0 && OPEN_EXT.has(name.slice(dot + 1));
}

// 2026-12-10: Opens a snapshot file as a read-only copy. The original and the storage folder are unchanged.
async function openSnapshotFile(snapshotId, path) {
  toast(t("여는 중입니다…"));
  try {
    await invoke("open_snapshot_file", { projectPath: state.selectedPath, snapshotId, path });
  } catch (e) {
    toast(t("파일을 열지 못했습니다: {e}", { e: displayText(String(e)) }), true);
  }
}

/** Deleted files open from the snapshot before the change; others from this snapshot. */
function openChangedFile(change) {
  const { found } = historyState;
  if (!found) return;
  if (change.kind === "deleted") {
    if (found.base_id !== null) openSnapshotFile(found.base_id, change.path);
  } else {
    openSnapshotFile(found.snapshot_id, change.path);
  }
}

function canCompare(path) {
  const name = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  const dot = name.lastIndexOf(".");
  return dot < 0 || !NO_COMPARE_EXT.has(name.slice(dot + 1));
}

function openDiffIfComparable(snapshotId, path, baseId) {
  if (!canCompare(path)) {
    toast(t("이 파일은 문서·이미지 같은 형식이라 내용 비교를 할 수 없습니다. 롤백은 됩니다."));
    return;
  }
  openDiff(snapshotId, path, baseId);
}

function buildChangeItem(change, maxSize) {
  const { found } = historyState;
  const kind = CHANGE_KINDS[change.kind];
  const row = scopeElement("div", `change-row change-${change.kind}`, "");
  const name = change.path.slice(change.path.lastIndexOf("/") + 1);
  const icon = scopeElement("span", `icon ${change.is_folder ? "folder" : "file"}`, "");
  icon.innerHTML = change.is_folder ? ICONS.folder : ICONS.file;
  const label = skipI18n(scopeElement("span", "change-name", name));
  label.title = change.path;
  const nameCell = scopeElement("span", "change-name-cell", "");
  nameCell.append(label, ...annotationBadges(change.path, change.is_folder));
  if (!change.is_folder) {
    const suggestion = suggestionFor(change.path, false);
    if (suggestion && !suggestion.folder) nameCell.append(suggestionChip(suggestion));
  }
  row.append(
    scopeElement("span", "change-mark", kind.mark),
    icon,
    nameCell,
    scopeElement("span", "change-kind", change.is_folder ? t("폴더 {label}", { label: kind.label }) : kind.label)
  );
  const comparable = change.is_folder || canCompare(change.path);
  const compare = scopeElement("span", "change-compare", comparable ? "" : t("비교 불가"));
  if (!comparable) compare.title = t("문서·이미지 같은 형식이라 줄 단위 비교를 할 수 없습니다. 롤백은 됩니다.");
  row.append(compare);
  row.addEventListener("contextmenu", (e) => openChangeMenu(e, change));
  if (change.is_folder) {
    return row;
  }
  const size = (bytes) => (bytes == null ? "?" : formatBytes(bytes));
  const sizes = scopeElement("span", "change-size", {
    created: size(change.after_size),
    modified: `${size(change.before_size)} → ${size(change.after_size)}`,
    deleted: size(change.before_size),
  }[change.kind]);
  if (change.kind === "modified" && change.before_size != null && change.after_size != null) {
    const delta = change.after_size - change.before_size;
    if (delta !== 0) {
      sizes.append(scopeElement("span", `change-delta ${delta > 0 ? "up" : "down"}`, `${delta > 0 ? "+" : "-"}${formatBytes(Math.abs(delta))}`));
    }
  }
  row.append(sizes, sizeBar(change.after_size ?? change.before_size ?? 0, maxSize));

  const actions = scopeElement("span", "row-actions", "");
  const openable = !comparable && canOpenFile(change.path);
  // 2026-12-10: Documents that cannot be compared get an open-file button instead of a content view.
  const view = openable
    ? actionButton(t("파일 열기"), "row-action", () => openChangedFile(change), t("이 회차의 파일을 연결된 프로그램으로 읽기 전용으로 엽니다"))
    : actionButton(t("내용 보기"), "row-action", () => openDiffIfComparable(found.snapshot_id, change.path, found.base_id));
  if (!openable && !comparable) {
    view.disabled = true;
    view.title = t("내용 비교를 할 수 없는 형식입니다");
  }
  actions.append(view);
  if (found.base_id !== null) {
    actions.append(actionButton(t("변경 전으로"), "row-action", () => openRollbackModal(found.base_id, change.path), t("이 파일만 #{base_id} 상태로 되돌립니다. 실행 전에 확인합니다.", { base_id: found.base_id })));
  }
  actions.append(actionButton(t("이 회차로"), "row-action", () => openRollbackModal(found.snapshot_id, change.path), t("이 파일만 #{snapshot_id} 상태로 되돌립니다. 실행 전에 확인합니다.", { snapshot_id: found.snapshot_id })));
  row.append(actions);
  row.addEventListener("dblclick", () => {
    if (openable) openChangedFile(change);
    else openDiffIfComparable(found.snapshot_id, change.path, found.base_id);
  });
  return row;
}

async function addProject() {
  const $btn = document.getElementById("btn-add");
  if ($btn.disabled) return;
  $btn.disabled = true;
  try {
    const picked = await invoke("pick_folder");
    if (!picked) return;
    const pathAtStart = state.selectedPath;
    const viewAtStart = state.view;
    // 2026-12-10: If the storage folder has earlier history for this folder, ask whether to continue it.
    let continueId = null;
    let found = [];
    try {
      found = await invoke("find_previous_history", { path: picked });
    } catch (_) {
      found = [];
    }
    if (found.length) {
      const choice = await askPreviousHistory(found);
      if (choice === undefined) return;
      continueId = choice;
    }
    $btn.textContent = t("저장 중…");
    const info = await invoke("register_project", { path: picked, continueId });
    if (continueId) toast(t("이어서 등록됨: {name}", { name: info.name }));
    else toast(t("등록됨: {name}", { name: info.name }));
    await refreshProjects();
    // If the screen changed or a dialog opened while waiting, leave the screen as is.
    const moved = state.selectedPath !== pathAtStart || state.view !== viewAtStart;
    const modalOpen = document.querySelector(".diff-modal:not(.hidden):not(#task-popup)");
    if (!moved && !modalOpen) await showProject(info.path);
  } catch (e) {
    toast(t("등록 실패: {e}", { e }), true);
  } finally {
    $btn.disabled = false;
    $btn.textContent = t("+ 추가");
  }
}

async function manualSnap() {
  if (!state.selectedPath) return;
  try {
    const note = prompt(t("스냅샷 설명 (비워두면 '수동 스냅샷'):"), "");
    if (note === null) return;
    const result = await invoke("create_manual_snapshot", {
      projectPath: state.selectedPath,
      note: note || "",
    });
    if (result === null) {
      toast(t("변경 없음 — 스냅샷 생략"));
    } else {
      toast(t("스냅샷 #{result} 저장됨", { result }));
    }
    await refreshProjects();
  } catch (e) {
    toast(t("스냅샷 실패: {e}", { e }), true);
  }
}

// ---- About ----

const $aboutModal = document.getElementById("about-modal");

function aboutOpen() {
  return !$aboutModal.classList.contains("hidden");
}

async function openAbout() {
  $aboutModal.classList.remove("hidden");
  $aboutModal.setAttribute("aria-hidden", "false");
  try {
    document.getElementById("about-version").textContent = t("버전 {v}", { v: await invoke("get_app_version") });
  } catch (_) {}
}

function closeAbout() {
  $aboutModal.classList.add("hidden");
  $aboutModal.setAttribute("aria-hidden", "true");
}

$aboutModal.addEventListener("click", (e) => {
  if (e.target.closest("[data-close-about]")) closeAbout();
});
listen("show-about", openAbout);

const $unregisterModal = document.getElementById("unregister-modal");
const $btnUnregisterRun = document.getElementById("btn-unregister-run");
const $unregisterConfirm = document.getElementById("unregister-confirm");
const unregisterState = { open: false, path: null, name: "", info: null, error: null, busy: false, request: 0 };

function unregisterMode() {
  return document.querySelector('input[name="unregister-mode"]:checked').value;
}

function renderUnregister() {
  const { info, error, busy, name } = unregisterState;
  const deleting = unregisterMode() === "delete";
  const hint = document.getElementById("unregister-delete-hint");
  if (error) hint.textContent = t("지울 수 없습니다: {error}", { error: displayText(error) });
  else if (!info) hint.textContent = t("백업 데이터 용량을 확인하는 중입니다…");
  else hint.textContent = t("보관소의 이 프로젝트 백업 데이터(회차 {snapshots}개 · {size})와 원본 폴더의 연결 파일을 지워 용량을 확보합니다.", { snapshots: info.snapshots.toLocaleString(), size: formatBytes(info.bytes) });
  document.getElementById("unregister-danger").classList.toggle("hidden", !deleting || !info);
  const marks = document.getElementById("unregister-marks");
  const marked = info ? info.marks : [];
  marks.classList.toggle("hidden", marked.length === 0);
  if (marked.length > 0) {
    const shown = marked.slice(0, 5).join(", ");
    marks.textContent = marked.length > 5
      ? tn("중요 표시한 항목 {n}개의 백업도 함께 지워집니다: {shown} 외", { n: marked.length, shown })
      : tn("중요 표시한 항목 {n}개의 백업도 함께 지워집니다: {shown}", { n: marked.length, shown });
  }
  const confirmed = $unregisterConfirm.value.trim() === name;
  $btnUnregisterRun.textContent = deleting ? (busy ? t("지우는 중…") : t("백업 데이터까지 삭제")) : t("등록 해제");
  $btnUnregisterRun.disabled = busy || (deleting && (!info || !confirmed));
}

async function unregister() {
  if (!state.selectedPath || unregisterState.open) return;
  const info = state.projects.find((p) => p.path === state.selectedPath);
  const request = ++unregisterState.request;
  Object.assign(unregisterState, {
    open: true, path: state.selectedPath, name: info ? info.name : "", info: null, error: null, busy: false,
  });
  document.getElementById("unregister-title").textContent = t("등록 해제 — {name}", { name: unregisterState.name });
  document.getElementById("unregister-path").textContent = displayPath(state.selectedPath);
  skipI18n(document.getElementById("unregister-name")).textContent = unregisterState.name;
  document.querySelector('input[name="unregister-mode"][value="keep"]').checked = true;
  $unregisterConfirm.value = "";
  renderUnregister();
  $unregisterModal.classList.remove("hidden");
  $unregisterModal.setAttribute("aria-hidden", "false");
  try {
    const plan = await invoke("get_removal_info", { path: unregisterState.path });
    if (request !== unregisterState.request) return;
    unregisterState.info = plan;
  } catch (e) {
    if (request !== unregisterState.request) return;
    unregisterState.error = String(e);
  }
  renderUnregister();
}

function closeUnregister() {
  if (!unregisterState.open || unregisterState.busy) return;
  unregisterState.open = false;
  unregisterState.request += 1;
  $unregisterModal.classList.add("hidden");
  $unregisterModal.setAttribute("aria-hidden", "true");
}

async function runUnregister() {
  if (!unregisterState.open || unregisterState.busy) return;
  const deleting = unregisterMode() === "delete";
  if (deleting && (!unregisterState.info || $unregisterConfirm.value.trim() !== unregisterState.name)) return;
  unregisterState.busy = true;
  renderUnregister();
  const path = unregisterState.path;
  try {
    const out = await invoke("unregister_project", { path, deleteData: deleting });
    unregisterState.busy = false;
    closeUnregister();
    if (out && out.warnings.length > 0) {
      alert(t("등록을 해제했지만 일부를 지우지 못했습니다.\n\n{v}", { v: out.warnings.map(displayText).join("\n") }));
    } else {
      toast(out ? t("등록 해제 · 백업 데이터 {size} 삭제", { size: formatBytes(out.freed_bytes) }) : t("등록 해제 · 백업 데이터는 보관소에 남겨 두었습니다"));
    }
    if (state.selectedPath === path) {
      state.selectedPath = null;
      showHome();
    }
  } catch (e) {
    unregisterState.busy = false;
    renderUnregister();
    alert(deleting
      ? t("삭제 실패\n\n{e}\n\n아무것도 지우지 않았고 등록도 그대로입니다.", { e: displayText(String(e)) })
      : t("등록 해제 실패\n\n{e}", { e: displayText(String(e)) }));
  }
  await refreshProjects();
  await loadCalendar();
}

$unregisterModal.addEventListener("click", (e) => {
  if (e.target.closest("[data-close-unregister]")) closeUnregister();
});
$unregisterModal.addEventListener("change", renderUnregister);
$unregisterConfirm.addEventListener("input", renderUnregister);
$btnUnregisterRun.addEventListener("click", runUnregister);

// ---- Original source move ----

const $srcMoveModal = document.getElementById("srcmove-modal");
const $btnSrcMoveRun = document.getElementById("btn-srcmove-run");
const srcMoveState = { open: false, path: null, name: "", parent: null, plan: null, error: null, busy: false, request: 0 };

function renderSourceMove() {
  const { parent, plan, error, busy } = srcMoveState;
  const $parent = document.getElementById("srcmove-parent");
  $parent.textContent = parent ? displayPath(parent) : t("폴더를 고르세요");
  $parent.classList.toggle("muted", !parent);
  document.getElementById("srcmove-to").textContent = plan ? displayPath(plan.dest) : "";
  const $error = document.getElementById("srcmove-error");
  $error.textContent = error ? displayText(error) : "";
  $error.classList.toggle("hidden", !error);
  let method = "";
  let lacking = false;
  if (plan && !plan.copy) {
    method = t("같은 드라이브라 폴더 이름만 바꿉니다. 바로 끝납니다.");
  } else if (plan) {
    lacking = plan.free_bytes != null && plan.free_bytes < plan.required_bytes;
    method = t("다른 드라이브라 파일 {files}개({size})를 복사하고 하나씩 원본과 비교한 뒤, 옛 위치의 폴더를 지웁니다.", { files: plan.files.toLocaleString(), size: formatBytes(plan.bytes) });
    if (plan.free_bytes != null) method += t(" 옮길 드라이브 여유 공간 {size}.", { size: formatBytes(plan.free_bytes) });
    if (lacking) method += t(" 여유 공간이 부족합니다.");
  } else if (parent && !error) {
    method = t("확인하는 중입니다…");
  }
  document.getElementById("srcmove-method").textContent = method;
  document.getElementById("btn-srcmove-pick").disabled = busy;
  $btnSrcMoveRun.disabled = busy || !plan || lacking;
  $btnSrcMoveRun.textContent = busy ? t("옮기는 중…") : t("이관하기");
}

function openSourceMove(project) {
  if (srcMoveState.open) return;
  srcMoveState.request += 1;
  Object.assign(srcMoveState, { open: true, path: project.path, name: project.name, parent: null, plan: null, error: null, busy: false });
  document.getElementById("srcmove-title").textContent = t("원본소스 이관 — {name}", { name: project.name });
  document.getElementById("srcmove-from").textContent = displayPath(project.path);
  renderSourceMove();
  $srcMoveModal.classList.remove("hidden");
  $srcMoveModal.setAttribute("aria-hidden", "false");
  pickSourceMoveParent();
}

function closeSourceMove() {
  if (!srcMoveState.open || srcMoveState.busy) return;
  srcMoveState.open = false;
  srcMoveState.request += 1;
  $srcMoveModal.classList.add("hidden");
  $srcMoveModal.setAttribute("aria-hidden", "true");
}

async function pickSourceMoveParent() {
  if (!srcMoveState.open || srcMoveState.busy) return;
  const request = ++srcMoveState.request;
  const picked = await invoke("pick_folder");
  if (request !== srcMoveState.request || !picked) return;
  Object.assign(srcMoveState, { parent: picked, plan: null, error: null });
  renderSourceMove();
  try {
    const plan = await invoke("plan_source_move", { path: srcMoveState.path, destParent: picked });
    if (request !== srcMoveState.request) return;
    srcMoveState.plan = plan;
  } catch (e) {
    if (request !== srcMoveState.request) return;
    srcMoveState.error = String(e);
  }
  renderSourceMove();
}

async function runSourceMove() {
  const { open, busy, plan, parent, path, name } = srcMoveState;
  if (!open || busy || !plan) return;
  srcMoveState.busy = true;
  srcMoveState.error = null;
  renderSourceMove();
  try {
    const out = await invoke("move_project_source", { path, destParent: parent });
    srcMoveState.busy = false;
    closeSourceMove();
    const notes = [];
    if (out.leftover) notes.push(t("옛 위치의 폴더를 다 지우지 못했습니다. 다음에 켤 때 다시 지웁니다:\n{leftover}", { leftover: displayPath(out.leftover) }));
    notes.push(...out.warnings.map(displayText));
    if (notes.length > 0) alert(t("{name} 이관을 마쳤습니다.\n\n{v}", { name, v: notes.join("\n") }));
    else toast(t("{name}: {path} 로 옮겼습니다", { name, path: displayPath(out.path) }));
    // 2026-12-03: The selection must switch to the new path before reloading the list, or the missing old path sends it back home.
    if (state.selectedPath === path) state.selectedPath = out.path;
    await refreshProjects();
  } catch (e) {
    srcMoveState.busy = false;
    srcMoveState.error = String(e);
    renderSourceMove();
    await refreshProjects();
  }
}

$srcMoveModal.addEventListener("click", (e) => {
  if (e.target.closest("[data-close-srcmove]")) closeSourceMove();
});
document.getElementById("btn-srcmove-pick").addEventListener("click", pickSourceMoveParent);
$btnSrcMoveRun.addEventListener("click", runSourceMove);

const rollbackModalState = {
  open: false,
  path: null,          // Target project fixed when the dialog opens. Kept even if the selection changes.
  request: 0,          // Number that distinguishes late query results from an earlier dialog.
  snapshotId: null,
  busy: false,
  mode: null,          // 'files' | 'full'. Chosen explicitly so a full rollback is not done by mistake.
  loaded: false,
  files: [],           // [{path, kind: 'create'|'modify'|'delete', folder}, ...]
  selected: new Set(), // Set of paths checked for per-file rollback.
  damaged: new Set(),  // Paths that cannot be restored because their backup data is damaged.
  search: "",
  filter: "all",       // 'all' | 'modify' | 'create' | 'delete'
  protectedSet: new Set(), // Paths covered by restore protection (guard). Checkbox disabled.
};
const $rollbackModal = document.getElementById("rollback-modal");
const $rollbackTargetId = document.getElementById("rollback-target-id");
const $rollbackMeta = document.getElementById("rollback-meta");
const $rollbackSummary = document.getElementById("rollback-summary");
const $rollbackFilelist = document.getElementById("rollback-filelist");
const $btnRollbackConfirm = document.getElementById("btn-rollback-confirm");

const $rollbackWarning = document.getElementById("rollback-warning");
const $rollbackSearch = document.getElementById("rollback-search");
const $rollbackModes = [...document.querySelectorAll('input[name="rollback-mode"]')];
const ROLLBACK_MAX_ROWS = 500;

function setRollbackWarning(lines) {
  $rollbackWarning.textContent = lines.join("\n");
  $rollbackWarning.classList.toggle("hidden", lines.length === 0);
}

/** With `onlyPath`, opens per-file rollback with only that file selected. */
/** Notifies and returns true if a rollback stopped midway. No other restore or delete starts in this state. */
function blockedByPendingRestore() {
  const info = state.projects.find((p) => p.path === state.selectedPath);
  if (!info || !info.restore_pending) return false;
  toast(t("중간에 멈춘 롤백이 있습니다. 위의 안내에서 이어서 롤백하거나 롤백 전으로 되돌리세요"), true);
  return true;
}

async function openRollbackModal(id, onlyPath = null) {
  if (!state.selectedPath || rollbackModalState.busy) return;
  if (blockedByPendingRestore()) return;
  const projectPath = state.selectedPath;
  const request = ++rollbackModalState.request;
  rollbackModalState.open = true;
  rollbackModalState.path = projectPath;
  rollbackModalState.files = [];
  rollbackModalState.selected = new Set();
  rollbackModalState.protectedSet = new Set();
  rollbackModalState.damaged = new Set();
  rollbackModalState.mode = null;
  rollbackModalState.loaded = false;
  rollbackModalState.search = "";
  $rollbackSearch.value = "";
  for (const radio of $rollbackModes) {
    radio.checked = false;
    radio.disabled = true;
  }
  setRollbackWarning([]);
  rollbackModalState.snapshotId = id;
  rollbackModalState.busy = false;
  $rollbackTargetId.textContent = `#${id}`;
  $rollbackMeta.textContent = t("스냅샷 정보 조회 중…");
  $rollbackSummary.innerHTML = "";
  $rollbackFilelist.innerHTML = `<p class="muted">${t("변경 사항 계산 중…")}</p>`;
  updateRollbackConfirmButton();
  $rollbackModal.classList.remove("hidden");
  $rollbackModal.setAttribute("aria-hidden", "false");

  try {
    const [detail, preview] = await Promise.all([
      invoke("get_snapshot_detail", {
        projectPath,
        snapshotId: id,
      }),
      invoke("preview_rollback", {
        projectPath,
        snapshotId: id,
      }),
    ]);
    if (request !== rollbackModalState.request) return;

    const when = detail && detail.timestamp ? detail.timestamp : "";
    const note = detail && detail.note ? noteText(detail.note) : "";
    $rollbackMeta.textContent = `${when} · ${note}`;

    // Apply the protection list: these files get disabled checkboxes and are not restored
    rollbackModalState.protectedSet = new Set(preview.protected || []);

    rollbackModalState.damaged = new Set(preview.damaged);

    const c = preview.to_create.length;
    const m = preview.to_modify.length;
    const d = preview.to_delete.length;
    const folders = preview.folders_to_create.length + preview.folders_to_delete.length;
    const u = preview.unchanged_count;

    const parts = [];
    if (c) parts.push(`<span class="ch-created">${t("+{c} 생성", { c })}</span>`);
    if (m) parts.push(`<span class="ch-modified">${t("~{m} 수정", { m })}</span>`);
    if (d) parts.push(`<span class="ch-deleted">${t("-{d} 삭제", { d })}</span>`);
    if (folders) parts.push(`<span>${t("빈 폴더 {folders}", { folders })}</span>`);
    parts.push(`<span class="muted">${t("· 그대로 {u}", { u })}</span>`);
    $rollbackSummary.innerHTML = parts.join(" ");

    const entries = (paths, kind, folder = false) => paths.map((path) => ({ path, kind, folder }));
    rollbackModalState.files = [
      ...entries(preview.to_create, "create"),
      ...entries(preview.to_modify, "modify"),
      ...entries(preview.to_delete, "delete"),
      ...entries(preview.folders_to_create, "create", true),
      ...entries(preview.folders_to_delete, "delete", true),
    ];
    rollbackModalState.filter = "all";
    rollbackModalState.loaded = true;

    const warnings = [];
    const info = state.projects.find((p) => p.path === projectPath);
    if (info && info.awaiting_baseline) {
      warnings.push(
        t("아직 최초 확정 전입니다. 지금 롤백하면 2차 스냅샷이 생겨 1차의 용량을 정리할 수 없게 될 수 있습니다.")
      );
    }
    if (preview.damaged.length > 0) {
      warnings.push(
        t("백업 데이터가 손상된 파일이 {n}개 있어 폴더 전체 롤백은 할 수 없습니다. 파일별 롤백으로 나머지를 되돌릴 수 있습니다.", { n: preview.damaged.length })
      );
    }
    if (onlyPath !== null) {
      rollbackModalState.mode = "files";
      if (rollbackModalState.files.some((f) => f.path === onlyPath)) {
        if (isRollbackSelectable(onlyPath)) rollbackModalState.selected.add(onlyPath);
        // Search for the chosen file so it is visible among many files.
        rollbackModalState.search = onlyPath;
        $rollbackSearch.value = onlyPath;
      } else {
        warnings.push(
          t("현재 파일이 이미 #{id}와 같거나 복원 방지·백업 제외 대상이라 되돌릴 내용이 없습니다: {onlyPath}", { id, onlyPath })
        );
      }
    }
    setRollbackWarning(warnings);

    if (rollbackModalState.files.length === 0) {
      $rollbackFilelist.innerHTML = `<p class="muted">${t("변경되는 항목이 없습니다. (현재 상태가 이 스냅샷과 동일)")}</p>`;
      updateRollbackConfirmButton();
    } else {
      for (const radio of $rollbackModes) {
        radio.disabled = radio.value === "full" && preview.damaged.length > 0;
        radio.checked = radio.value === rollbackModalState.mode;
      }
      rbRerender();
    }
  } catch (e) {
    if (request !== rollbackModalState.request) return;
    $rollbackFilelist.innerHTML = `<p class="muted">${escapeHtml(t("미리보기 조회 실패: {e}", { e: String(e) }))}</p>`;
  }
}

function isRollbackSelectable(path) {
  return !rollbackModalState.protectedSet.has(path) && !rollbackModalState.damaged.has(path);
}

/** Items matching the filter and search. */
function rbVisible() {
  const { files, filter, search } = rollbackModalState;
  const text = search.trim().replaceAll("\\", "/").toLowerCase();
  return files.filter(
    (f) => (filter === "all" || f.kind === filter) && f.path.toLowerCase().includes(text)
  );
}

function rbSelectedPaths() {
  const { files, selected } = rollbackModalState;
  const paths = files.map((f) => f.path).filter((p) => selected.has(p) && isRollbackSelectable(p));
  return [...new Set(paths)];
}

function rbRenderList() {
  const { files, selected, filter, protectedSet, damaged, mode } = rollbackModalState;
  const full = mode === "full";
  const byFiles = mode === "files";
  const visible = rbVisible();
  const selectable = visible.filter((f) => isRollbackSelectable(f.path));
  const allChecked = selectable.length > 0 && selectable.every((f) => selected.has(f.path));
  const count = (kind) => files.filter((f) => f.kind === kind).length;
  const kindText = { create: t("생성"), modify: t("수정"), delete: t("삭제") };

  const rows = visible
    .slice(0, ROLLBACK_MAX_ROWS)
    .map((f) => {
      const path = escapeHtml(f.path);
      const isProt = protectedSet.has(f.path);
      const isDamaged = damaged.has(f.path);
      const canSelect = !isProt && !isDamaged;
      const chk = canSelect && (full || (byFiles && selected.has(f.path))) ? "checked" : "";
      const chkAttr = byFiles && canSelect ? "" : "disabled";
      const guardTitle = isProt
        ? t("복원 방지 해제 — 이후 롤백에서 다시 복원 대상이 됨")
        : t("이 파일을 복원 방지 등록 — 이후 어떤 롤백에도 영향 없음");
      const guard = f.folder
        ? ""
        : `<button class="rb-guard-toggle${isProt ? " on" : ""}" data-path="${path}" type="button" title="${guardTitle}">${isProt ? t("해제") : t("보호")}</button>`;
      return `<label class="rb-row rb-row-${f.kind}${isProt ? " rb-row-protected" : ""}">
        <input type="checkbox" class="rb-check" data-path="${path}" ${chk} ${chkAttr}/>
        <span class="rb-badge rb-badge-${f.kind}">${kindText[f.kind]}</span>
        <span class="rb-path" title="${path}" data-i18n-skip>${path}</span>
        ${f.folder ? `<span class="muted">${t("빈 폴더")}</span>` : ""}
        ${isDamaged ? `<span class="rb-badge rb-badge-delete">${t("손상")}</span>` : ""}
        ${isProt ? `<span class="rb-protected-tag">${t("보호 중")}</span>` : ""}
        ${f.path.endsWith(NOTES_FILE) ? `<span class="rb-note-tag" title="${t("공유 메모 파일입니다. 롤백하면 그 회차의 메모로 바뀝니다.")}">${t("메모")}</span>` : ""}
        ${annot.path === rollbackModalState.path && isMarked(f.path, f.folder) ? `<span class="rb-mark-tag">${t("중요")}</span>` : ""}
        ${guard}
      </label>`;
    })
    .join("");
  const more = visible.length > ROLLBACK_MAX_ROWS
    ? `<div class="rb-row muted">${t("외 {n}개는 검색해서 찾으세요. 전체 선택에는 포함됩니다.", { n: visible.length - ROLLBACK_MAX_ROWS })}</div>`
    : "";

  const mkFilterBtn = (key, label, n) => {
    if (n === 0 && key !== "all") return "";
    const active = filter === key ? "active" : "";
    return `<button class="rb-filter ${active}" data-filter="${key}" type="button">${label} (${n})</button>`;
  };

  const total = new Set(files.map((f) => f.path).filter(isRollbackSelectable)).size;
  const chosen = full ? total : byFiles ? rbSelectedPaths().length : 0;
  return `
    <div class="rb-toolbar">
      <label class="rb-select-all" title="${t("필터와 검색에 맞는 항목을 모두 선택합니다")}">
        <input type="checkbox" id="rb-select-all" ${full || (byFiles && allChecked) ? "checked" : ""} ${byFiles && selectable.length > 0 ? "" : "disabled"}/>
        <span>${t("전체 선택")}</span>
      </label>
      <div class="rb-filter-group">
        ${mkFilterBtn("all", t("전체"), files.length)}
        ${mkFilterBtn("modify", t("수정"), count("modify"))}
        ${mkFilterBtn("create", t("생성"), count("create"))}
        ${mkFilterBtn("delete", t("삭제"), count("delete"))}
      </div>
      <div class="rb-count">${t("선택:")} <b>${chosen}</b> / ${total}</div>
    </div>
    <div class="rb-list">${rows || `<p class="muted" style="padding:10px;">${t("표시할 항목 없음")}</p>`}${more}</div>
  `;
}

async function toggleGuard(path) {
  const protectedSet = rollbackModalState.protectedSet;
  const wasProtected = protectedSet.has(path);
  try {
    if (wasProtected) {
      await invoke("remove_guard", {
        projectPath: rollbackModalState.path,
        path,
      });
      protectedSet.delete(path);
      toast(t("복원 방지 해제됨: {path}", { path }));
    } else {
      await invoke("add_guard", {
        projectPath: rollbackModalState.path,
        path,
        kind: "file",
        reason: null,
      });
      protectedSet.add(path);
      // Uncheck immediately on protection; rollback does not affect it anyway, so the UI stays consistent
      rollbackModalState.selected.delete(path);
      toast(t("복원 방지 등록됨: {path}", { path }));
    }
    rbRerender();
  } catch (e) {
    toast(t("복원 방지 설정 실패: {e}", { e }), true);
  }
}

function rbRerender() {
  // Keep the scroll position when redrawing the list.
  const list = $rollbackFilelist.querySelector(".rb-list");
  const top = list ? list.scrollTop : 0;
  $rollbackFilelist.innerHTML = rbRenderList();
  $rollbackFilelist.querySelector(".rb-list").scrollTop = top;
  updateRollbackConfirmButton();
}

function updateRollbackConfirmButton() {
  const { files, mode, loaded, busy } = rollbackModalState;
  let text = t("롤백 방식 선택");
  let enabled = false;
  if (busy) {
    text = t("실행 중…");
  } else if (loaded && files.length === 0) {
    text = t("변경 없음");
  } else if (mode === "full") {
    text = t("폴더 전체 롤백");
    enabled = files.some((f) => isRollbackSelectable(f.path));
  } else if (mode === "files") {
    const count = rbSelectedPaths().length;
    text = count > 0 ? t("선택한 {count}개만 롤백", { count }) : t("롤백할 항목 선택");
    enabled = count > 0;
  }
  $btnRollbackConfirm.textContent = text;
  $btnRollbackConfirm.disabled = !enabled;
}

function closeRollbackModal() {
  if (!rollbackModalState.open) return;
  if (rollbackModalState.busy) return;
  rollbackModalState.open = false;
  rollbackModalState.request += 1;
  rollbackModalState.path = null;
  rollbackModalState.snapshotId = null;
  $rollbackModal.classList.add("hidden");
  $rollbackModal.setAttribute("aria-hidden", "true");
}

/** Restore result: counts actually written and deleted, and the snapshot holding the prior state. */
function restoreSummary(out) {
  const parts = [t("쓴 파일 {v}개", { v: out.restored ?? 0 }), t("지운 파일 {v}개", { v: out.deleted ?? 0 })];
  parts.push(out.autosave_id ? t("바꾸기 전 상태는 #{autosave_id}에 보존", { autosave_id: out.autosave_id }) : t("바꾸기 전 상태는 이미 최신 회차에 있음"));
  return ` · ${parts.join(" · ")}`;
}

/** If only part was restored, reports the failed files and returns true. */
function alertRestoreFailures(task, out) {
  if (out.failed.length === 0) return false;
  // 2026-12-08: Backend failure messages arrive in the UI language. Both the Korean and English "(skipped)" suffixes mark skipped files.
  const skipMark = / \((?:건너뜀|skipped)\)/;
  const skipped = out.failed.filter((f) => skipMark.test(f));
  const failed = out.failed.filter((f) => !skipMark.test(f));
  if (failed.length === 0) {
    const shown = skipped.slice(0, 10).map((f) => f.replace(/ \((?:건너뜀|skipped)\).*$/, "")).join("\n");
    const more = skipped.length > 10 ? t("\n외 {n}개", { n: skipped.length - 10 }) : "";
    alert(
      t("{task} 중에 다른 프로그램이 바꾼 파일 {n}개는 덮어쓰지 않고 그대로 두었습니다. 나머지는 바뀌었습니다.\n\n", { task, n: skipped.length }) +
        `${shown}${more}\n\n` +
        t("위 안내에서 고르세요.\n") +
        t("- 이어서 롤백: 이 파일들도 되돌립니다. 지금 내용은 먼저 자동 보존 회차에 저장합니다.\n") +
        t("- 롤백 전으로: 이번 작업 전 상태로 모두 되돌립니다.")
    );
    return true;
  }
  const shown = out.failed.slice(0, 10).join("\n");
  const more = out.failed.length > 10 ? t("\n외 {n}개", { n: out.failed.length - 10 }) : "";
  alert(
    t("{task}를 완료하지 못했습니다. 아래 파일을 제외한 나머지만 바뀌었습니다.\n", { task }) +
      t("파일을 사용 중인 프로그램을 닫거나 디스크 공간을 확인한 뒤 '이어서 롤백'을 누르세요.\n\n{shown}{more}", { shown, more })
  );
  return true;
}

async function confirmRollback() {
  const id = rollbackModalState.snapshotId;
  const projectPath = rollbackModalState.path;
  if (id == null || !projectPath || rollbackModalState.busy) return;
  const { mode } = rollbackModalState;
  if (mode !== "files" && mode !== "full") return;
  // Per-file rollback sends only the chosen items even if all are chosen. Files changed after the preview are not touched.
  const partial = mode === "files";
  const selectedPaths = partial ? rbSelectedPaths() : [];
  if (partial && selectedPaths.length === 0) return;
  const affected = partial ? selectedPaths : rollbackModalState.files.map((f) => f.path).filter(isRollbackSelectable);
  const markedPaths = annot.path === projectPath ? [...new Set(affected)].filter((p) => isMarked(p)) : [];
  if (!confirmMarked(t("롤백하시겠습니까"), markedPaths)) return;

  rollbackModalState.busy = true;
  updateRollbackConfirmButton();
  try {
    const out = partial
      ? await invoke("rollback_selected_snapshot", {
          projectPath,
          snapshotId: id,
          paths: selectedPaths,
        })
      : await invoke("rollback_snapshot", {
          projectPath,
          snapshotId: id,
        });
    rollbackModalState.busy = false;
    closeRollbackModal();
    if (!alertRestoreFailures(t("롤백"), out)) {
      toast(t("#{id}로 롤백 완료{v}", { id, v: restoreSummary(out) }));
    }
    await refreshProjects();
    await loadAnnotations(true);
    await notifyRecoveredFiles();
  } catch (e) {
    rollbackModalState.busy = false;
    updateRollbackConfirmButton();
    alert(t("롤백 실패\n\n{e}", { e }));
  }
}

$rollbackModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.closeRollback === "1") closeRollbackModal();
});
document.getElementById("btn-rollback-cancel").addEventListener("click", closeRollbackModal);
document.getElementById("btn-rollback-cancel2").addEventListener("click", closeRollbackModal);
$btnRollbackConfirm.addEventListener("click", confirmRollback);
for (const radio of $rollbackModes) {
  radio.addEventListener("change", () => {
    if (!radio.checked || rollbackModalState.busy) return;
    rollbackModalState.mode = radio.value;
    rbRerender();
  });
}
$rollbackSearch.addEventListener("input", () => {
  rollbackModalState.search = $rollbackSearch.value;
  if (rollbackModalState.files.length > 0) rbRerender();
});

// ---- Selective restore checkbox and filter event delegation ----
$rollbackFilelist.addEventListener("change", (e) => {
  const t = e.target;
  if (!t) return;
  if (t.classList && t.classList.contains("rb-check")) {
    const path = t.dataset.path;
    if (t.checked) rollbackModalState.selected.add(path);
    else rollbackModalState.selected.delete(path);
    rbRerender();
  } else if (t.id === "rb-select-all") {
    for (const f of rbVisible()) {
      if (!t.checked) rollbackModalState.selected.delete(f.path);
      else if (isRollbackSelectable(f.path)) rollbackModalState.selected.add(f.path);
    }
    rbRerender();
  }
});
$rollbackFilelist.addEventListener("click", (e) => {
  const t = e.target;
  if (!t || !t.classList) return;
  if (t.classList.contains("rb-filter")) {
    rollbackModalState.filter = t.dataset.filter;
    rbRerender();
  } else if (t.classList.contains("rb-guard-toggle")) {
    e.preventDefault();
    const path = t.dataset.path;
    if (path) toggleGuard(path);
  }
});

// ---- Undo / redo ----

const $btnUndoRestore = document.getElementById("btn-undo-restore");
const $btnRedoRestore = document.getElementById("btn-redo-restore");

let restoreRunning = false;

function setRestoreRunning(running) {
  restoreRunning = running;
  if (running) {
    $btnUndoRestore.disabled = true;
    $btnRedoRestore.disabled = true;
  }
}

async function refreshRestoreButtons() {
  if (restoreRunning) return;
  if (!state.selectedPath) {
    $btnUndoRestore.disabled = true;
    $btnRedoRestore.disabled = true;
    $btnUndoRestore.title = t("되돌릴 게 없습니다");
    $btnRedoRestore.title = t("다시할 게 없습니다");
    return;
  }
  try {
    const s = await invoke("get_restore_status", { projectPath: state.selectedPath });
    if (restoreRunning) return;
    $btnUndoRestore.disabled = !s.can_undo;
    $btnRedoRestore.disabled = !s.can_redo;
    $btnUndoRestore.title = s.undo_hint || t("되돌릴 게 없습니다");
    $btnRedoRestore.title = s.redo_hint || t("다시할 게 없습니다");
    renderRestoreBanner(s.pending);
  } catch (_) {
    $btnUndoRestore.disabled = true;
    $btnRedoRestore.disabled = true;
    renderRestoreBanner(null);
  }
}

const $restoreBanner = document.getElementById("proj-restore-banner");
const $btnRestoreResume = document.getElementById("btn-restore-resume");
const $btnRestoreCancel = document.getElementById("btn-restore-cancel");
const RESTORE_KINDS = { rollback: t("롤백"), undo: t("되돌리기"), redo: t("다시하기") };

function renderRestoreBanner(pending) {
  $restoreBanner.classList.toggle("hidden", !pending);
  if (!pending) return;
  const started = new Date(pending.started).toLocaleString(DATE_LOCALE);
  const scope = pending.selected ? tn("선택한 {n}개 파일", { n: pending.selected.length }) : t("폴더 전체");
  document.getElementById("proj-restore-detail").textContent =
    t("{started}에 시작한 {v}(#{target_id}, {scope})가 정전이나 강제 종료, 사용 중인 파일 때문에 일부만 바뀐 채 멈췄습니다. ", { started, v: RESTORE_KINDS[pending.kind], target_id: pending.target_id, scope }) +
    t("'이어서 롤백'은 #{target_id} 상태로 마무리하고, '롤백 전으로'는 시작하기 직전 상태(#{saved_id})로 되돌립니다.", { target_id: pending.target_id, saved_id: pending.saved_id });
  $btnRestoreResume.disabled = restoreRunning;
  $btnRestoreCancel.disabled = restoreRunning;
}

async function finishPendingRestore(command, task) {
  if (!state.selectedPath || restoreRunning) return;
  setRestoreRunning(true);
  $btnRestoreResume.disabled = true;
  $btnRestoreCancel.disabled = true;
  try {
    const out = await invoke(command, { projectPath: state.selectedPath });
    if (!out) toast(t("멈춘 롤백이 없습니다"));
    else if (!alertRestoreFailures(task, out)) toast(t("{task} 완료", { task }));
  } catch (e) {
    alert(t("{task} 실패\n\n{e}", { task, e }));
  } finally {
    setRestoreRunning(false);
  }
  await refreshProjects();
}

$btnRestoreResume.addEventListener("click", () => finishPendingRestore("resume_restore", t("이어서 롤백")));
$btnRestoreCancel.addEventListener("click", () => {
  if (confirm(t("롤백을 시작하기 직전 상태로 되돌립니다. 지금 상태도 자동 보존 회차로 저장됩니다. 계속할까요?"))) {
    finishPendingRestore("cancel_restore", t("롤백 전으로 되돌리기"));
  }
});

async function doUndoRestore() {
  if (!state.selectedPath || $btnUndoRestore.disabled || restoreRunning) return;
  setRestoreRunning(true);
  try {
    const out = await invoke("undo_restore", { projectPath: state.selectedPath });
    if (!out) {
      toast(t("더 되돌릴 게 없습니다"), true);
    } else if (!alertRestoreFailures(t("되돌리기"), out)) {
      toast(out.notice ? out.notice : t("되돌리기 완료{v}", { v: restoreSummary(out) }));
    }
  } catch (e) {
    alert(t("되돌리기 실패\n\n{e}", { e }));
  } finally {
    setRestoreRunning(false);
  }
  await refreshProjects();
}

async function doRedoRestore() {
  if (!state.selectedPath || $btnRedoRestore.disabled || restoreRunning) return;
  setRestoreRunning(true);
  try {
    const out = await invoke("redo_restore", { projectPath: state.selectedPath });
    if (!out) {
      toast(t("더 다시할 게 없습니다"), true);
    } else if (!alertRestoreFailures(t("다시하기"), out)) {
      toast(out.notice ? out.notice : t("다시하기 완료{v}", { v: restoreSummary(out) }));
    }
  } catch (e) {
    alert(t("다시하기 실패\n\n{e}", { e }));
  } finally {
    setRestoreRunning(false);
  }
  await refreshProjects();
}

$btnUndoRestore.addEventListener("click", doUndoRestore);
$btnRedoRestore.addEventListener("click", doRedoRestore);

document.getElementById("btn-find-store").addEventListener("click", () => checkMissingStore(true));

async function openDiff(snapshotId, filePath, baseId = null) {
  if (!state.selectedPath) return;
  const request = (diffState.request = (diffState.request || 0) + 1);
  diffState.open = true;
  diffState.filePath = filePath;
  diffState.snapshotId = snapshotId;

  $diffFilePath.textContent = filePath;
  $diffSnapInfo.textContent = t("(스냅샷 #{snapshotId})", { snapshotId });
  $diffBadge.textContent = "";
  $diffBadge.className = "diff-badge";
  $diffBody.className = "diff-body";
  $diffBody.innerHTML = `<div class="diff-loading">${t("불러오는 중…")}</div>`;
  $diffModal.classList.remove("hidden");
  $diffModal.setAttribute("aria-hidden", "false");

  try {
    const diff = await invoke("get_file_diff", {
      projectPath: state.selectedPath,
      snapshotId,
      baseId,
      filePath,
    });
    if (request !== diffState.request || !diffState.open) return;
    renderDiff(diff);
  } catch (e) {
    if (request !== diffState.request || !diffState.open) return;
    $diffBody.innerHTML = `<div class="diff-error">${escapeHtml(t("diff 조회 실패: {e}", { e: String(e) }))}</div>`;
  }
}

function renderDiff(diff) {
  setDiffNav([], []);
  const ct = diff.change_type || "modified";
  $diffBadge.textContent = ct;
  $diffBadge.className = `diff-badge ct-${ct}`;
  $diffSnapInfo.textContent =
    diff.previous_snapshot_id != null
      ? `(#${diff.previous_snapshot_id} → #${diff.snapshot_id})`
      : t("(스냅샷 #{snapshot_id})", { snapshot_id: diff.snapshot_id });

  // Remove the legacy unified view class; the new view handles its own background
  $diffBody.className = "diff-body";
  $diffBody.innerHTML = "";

  if (ct === "unchanged") {
    $diffBody.innerHTML = `<div class="diff-empty">${t("변경 없음")}</div>`;
    return;
  }

  if (ct === "created") {
    const header = t("신규 생성 (#{snapshot_id})", { snapshot_id: diff.snapshot_id });
    renderSinglePane(diff.after_content, "insert", header);
    return;
  }

  if (ct === "deleted") {
    const header = t("삭제됨 (#{previous_snapshot_id})", { previous_snapshot_id: diff.previous_snapshot_id });
    renderSinglePane(diff.before_content, "delete", header);
    return;
  }

  // modified (default)
  renderSplitDiff(diff);
}

function renderSplitDiff(diff) {
  const hunks = Array.isArray(diff.hunks) ? diff.hunks : [];
  if (hunks.length === 0) {
    $diffBody.innerHTML = `<div class="diff-empty">${t("변경 없음 (바이너리이거나 동일한 내용)")}</div>`;
    return;
  }

  // Build left/right line arrays
  const left = [];
  const right = [];
  for (const h of hunks) {
    const kind = h.kind || "context";
    const text = h.text != null ? h.text : "";
    if (kind === "context") {
      left.push({ lineNo: h.line_before, text, cls: "context" });
      right.push({ lineNo: h.line_after, text, cls: "context" });
    } else if (kind === "delete") {
      left.push({ lineNo: h.line_before, text, cls: "delete" });
      right.push({ lineNo: null, text: "", cls: "placeholder" });
    } else if (kind === "insert") {
      left.push({ lineNo: null, text: "", cls: "placeholder" });
      right.push({ lineNo: h.line_after, text, cls: "insert" });
    } else {
      // Unknown kind: put on both sides like context
      left.push({ lineNo: h.line_before, text, cls: "context" });
      right.push({ lineNo: h.line_after, text, cls: "context" });
    }
  }

  const split = document.createElement("div");
  split.className = "diff-split";

  const leftPane = buildPane(
    "left",
    t("변경 전 (#{v})", { v: diff.previous_snapshot_id != null ? diff.previous_snapshot_id : "?" }),
    left,
  );
  const rightPane = buildPane(
    "right",
    t("변경 후 (#{snapshot_id})", { snapshot_id: diff.snapshot_id }),
    right,
  );

  split.appendChild(leftPane);
  split.appendChild(rightPane);
  $diffBody.appendChild(split);

  // Synchronized scrolling (vertical + horizontal)
  const leftBody = leftPane.querySelector(".diff-pane-body");
  const rightBody = rightPane.querySelector(".diff-pane-body");
  let syncing = false;
  function mirror(from, to) {
    if (syncing) return;
    syncing = true;
    to.scrollTop = from.scrollTop;
    to.scrollLeft = from.scrollLeft;
    // Clear the flag on the next frame (prevents chained events)
    requestAnimationFrame(() => {
      syncing = false;
    });
  }
  leftBody.addEventListener("scroll", () => mirror(leftBody, rightBody));
  rightBody.addEventListener("scroll", () => mirror(rightBody, leftBody));

  // Group consecutive changed lines into one hunk.
  const blocks = [];
  left.forEach((ln, i) => {
    if (ln.cls === "context") return;
    const last = blocks[blocks.length - 1];
    if (last && last.end === i - 1) last.end = i;
    else blocks.push({ start: i, end: i });
  });
  setDiffNav(blocks, [leftBody, rightBody]);
}

function buildPane(side, headerText, lines) {
  const pane = document.createElement("div");
  pane.className = `diff-pane diff-pane-${side}`;

  const header = document.createElement("div");
  header.className = "diff-pane-header";
  header.textContent = headerText;
  pane.appendChild(header);

  const body = document.createElement("div");
  body.className = "diff-pane-body";
  const frag = document.createDocumentFragment();
  for (const ln of lines) {
    frag.appendChild(buildDiffLine(ln.lineNo, ln.text, ln.cls));
  }
  body.appendChild(frag);
  enableCodeCopy(body, headerText);
  pane.appendChild(body);

  return pane;
}

// ---- Change navigation in the content view ----

const $btnDiffNext = document.getElementById("btn-diff-next");
const diffNav = { blocks: [], bodies: [], index: -1 };

function setDiffNav(blocks, bodies) {
  diffNav.blocks = blocks;
  diffNav.bodies = bodies;
  diffNav.index = -1;
  $btnDiffNext.classList.toggle("hidden", blocks.length === 0);
  updateDiffNavLabel();
}

function updateDiffNavLabel() {
  const total = diffNav.blocks.length;
  $btnDiffNext.textContent = diffNav.index < 0
    ? t("변경된 곳 {total}곳 보기", { total })
    : t("변경된 곳 {v} / {total}", { v: diffNav.index + 1, total });
}

function moveDiffNav(step) {
  const total = diffNav.blocks.length;
  if (total === 0) return;
  const next = diffNav.index + step;
  for (const body of diffNav.bodies) {
    for (const row of body.querySelectorAll(".diff-line.nav-current")) row.classList.remove("nav-current");
  }
  if (next >= total || (step < 0 && next < 0)) {
    diffNav.index = -1;
    updateDiffNavLabel();
    toast(step > 0 ? t("더 이상 변경된 곳이 없습니다. 다시 누르면 처음부터 봅니다.") : t("첫 번째 변경된 곳입니다."));
    return;
  }
  diffNav.index = next < 0 ? total - 1 : next;
  const block = diffNav.blocks[diffNav.index];
  for (const body of diffNav.bodies) {
    const rows = body.children;
    for (let i = block.start; i <= block.end && i < rows.length; i++) rows[i].classList.add("nav-current");
  }
  const body = diffNav.bodies[0];
  const row = body.children[block.start];
  if (row) {
    // The other side follows through scroll sync.
    body.scrollTop = Math.max(0, row.offsetTop - body.clientHeight / 3);
  }
  updateDiffNavLabel();
}

$btnDiffNext.addEventListener("click", (e) => moveDiffNav(e.shiftKey ? -1 : 1));
window.addEventListener("keydown", (e) => {
  if (e.key !== "F8" || $diffModal.classList.contains("hidden")) return;
  e.preventDefault();
  moveDiffNav(e.shiftKey ? -1 : 1);
});

// ---- Content view size ----

const $btnDiffSize = document.getElementById("btn-diff-size");

function applyDiffSize(maximized) {
  $diffModal.classList.toggle("maximized", maximized);
  $btnDiffSize.textContent = maximized ? t("원래 크기") : t("최대화");
}

function toggleDiffSize() {
  const maximized = !$diffModal.classList.contains("maximized");
  applyDiffSize(maximized);
  try {
    localStorage.setItem("diff-maximized", maximized ? "1" : "0");
  } catch {}
}

$btnDiffSize.addEventListener("click", toggleDiffSize);
$diffModal.querySelector(".diff-head").addEventListener("dblclick", (e) => {
  if (e.target.closest("button")) return;
  toggleDiffSize();
});
try {
  applyDiffSize(localStorage.getItem("diff-maximized") === "1");
} catch {
  applyDiffSize(false);
}

// ---- Content view copy ----
// Copies only code, without line numbers and placeholder lines. Selection stays within one pane.

let activeCodeBody = null;

function codeLines(body) {
  return [...body.querySelectorAll(".diff-line:not(.kind-placeholder) .diff-text")];
}

function selectedCodeText(body) {
  const sel = window.getSelection();
  if (!sel || sel.rangeCount === 0 || sel.isCollapsed) return "";
  const range = sel.getRangeAt(0);
  if (!body.contains(range.commonAncestorContainer) && range.commonAncestorContainer !== body) return "";
  const out = [];
  for (const text of codeLines(body)) {
    if (!range.intersectsNode(text)) continue;
    const part = document.createRange();
    part.selectNodeContents(text);
    if (range.compareBoundaryPoints(Range.START_TO_START, part) > 0) part.setStart(range.startContainer, range.startOffset);
    if (range.compareBoundaryPoints(Range.END_TO_END, part) < 0) part.setEnd(range.endContainer, range.endOffset);
    out.push(part.toString());
  }
  return out.join("\n");
}

function allCodeText(body) {
  return codeLines(body).map((t) => t.textContent).join("\n");
}

function selectAllCode(body) {
  const lines = codeLines(body);
  if (lines.length === 0) return;
  const range = document.createRange();
  range.setStartBefore(lines[0]);
  range.setEndAfter(lines[lines.length - 1]);
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
}

function setActiveCodeBody(body) {
  activeCodeBody = body;
  for (const other of $diffBody.querySelectorAll(".diff-pane-body")) {
    other.classList.toggle("no-select", other !== body);
  }
}

function enableCodeCopy(body, label) {
  body.tabIndex = 0;
  body.addEventListener("mousedown", (e) => {
    if (e.button === 0 || e.button === 2) setActiveCodeBody(body);
  });
  body.addEventListener("copy", (e) => {
    const text = selectedCodeText(body);
    if (!text) return;
    e.preventDefault();
    e.clipboardData.setData("text/plain", text);
  });
  body.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    e.stopPropagation();
    setActiveCodeBody(body);
    const selected = selectedCodeText(body);
    const lineEl = e.target.closest && e.target.closest(".diff-line:not(.kind-placeholder)");
    const lineText = lineEl ? lineEl.querySelector(".diff-text").textContent : null;
    const lineNo = lineEl ? lineEl.querySelector(".line-no").textContent : "";
    openMenu(e.clientX, e.clientY, [
      { label: t("복사 (Ctrl+C)"), disabled: !selected, onClick: () => copyText(selected, t("선택한 내용을 복사했습니다")) },
      lineText !== null
        ? { label: lineNo ? t("{lineNo}번 줄 복사", { lineNo }) : t("이 줄 복사"), onClick: () => copyText(lineText, t("줄을 복사했습니다")) }
        : null,
      "-",
      { label: t("모두 선택 (Ctrl+A)"), onClick: () => selectAllCode(body) },
      { label: t("{v} 전체 복사", { v: label.replace(/\s*\(.*\)$/, "") }), onClick: () => copyText(allCodeText(body), t("전체 내용을 복사했습니다")) },
    ]);
  });
}

window.addEventListener("keydown", (e) => {
  if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "a") return;
  if ($diffModal.classList.contains("hidden")) return;
  if (e.target && e.target.closest && e.target.closest("input, textarea")) return;
  const body = activeCodeBody && $diffBody.contains(activeCodeBody)
    ? activeCodeBody
    : $diffBody.querySelector(".diff-pane-body");
  if (!body) return;
  e.preventDefault();
  setActiveCodeBody(body);
  selectAllCode(body);
});

function buildDiffLine(lineNo, text, cls) {
  const line = document.createElement("div");
  line.className = `diff-line kind-${cls}`;

  const no = document.createElement("span");
  no.className = "line-no";
  no.textContent = lineNo != null ? String(lineNo) : "";

  const t = document.createElement("span");
  t.className = "diff-text";
  // A placeholder keeps the line height with a single space
  t.textContent = cls === "placeholder" ? " " : text != null ? text : "";

  line.appendChild(no);
  line.appendChild(t);
  return line;
}

function renderSinglePane(content, kindClass, headerText) {
  const single = document.createElement("div");
  single.className = "diff-single";

  const header = document.createElement("div");
  header.className = "diff-pane-header";
  header.textContent = headerText;
  single.appendChild(header);

  const body = document.createElement("div");
  body.className = "diff-pane-body";

  const text = content != null ? String(content) : "";
  // Handle empty content
  if (text.length === 0) {
    const empty = document.createElement("div");
    empty.className = "diff-empty";
    empty.textContent = t("(내용 없음)");
    body.appendChild(empty);
  } else {
    // Drop the trailing empty line split produces when the text ends with a newline
    const raw = text.endsWith("\n") ? text.slice(0, -1) : text;
    const lines = raw.split("\n");
    const frag = document.createDocumentFragment();
    for (let i = 0; i < lines.length; i++) {
      frag.appendChild(buildDiffLine(i + 1, lines[i], kindClass));
    }
    body.appendChild(frag);
  }
  enableCodeCopy(body, headerText);

  single.appendChild(body);
  $diffBody.appendChild(single);
}

function closeDiff() {
  if (!diffState.open) return;
  diffState.open = false;
  diffState.filePath = null;
  diffState.snapshotId = null;
  $diffModal.classList.add("hidden");
  $diffModal.setAttribute("aria-hidden", "true");
  $diffBody.innerHTML = "";
}

/** Opens a file listed in a snapshot in Explorer. With `folder`, opens the folder containing it. */
async function revealProjectItem(rel, folder) {
  if (!state.selectedPath || !rel) return;
  try {
    const note = await invoke("open_project_item", { projectPath: state.selectedPath, rel, folder });
    if (note) toast(note);
  } catch (e) {
    toast(t("탐색기 열기 실패: {e}", { e }), true);
  }
}

function openInExplorer() {
  return revealProjectItem(diffState.filePath, false);
}

function openFolder() {
  return revealProjectItem(diffState.filePath, true);
}

function toast(msg, danger = false) {
  $toast.textContent = displayText(msg);
  $toast.classList.toggle("danger", danger);
  $toast.classList.remove("hidden");
  clearTimeout(toast._t);
  toast._t = setTimeout(() => $toast.classList.add("hidden"), 2800);
}

function escapeHtml(s) {
  return String(s)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

// ---- Calendar logic ----

function pad2(n) {
  return n < 10 ? "0" + n : String(n);
}

function monthLabel(year, month) {
  if (IS_EN) return `${MONTHS_EN[month - 1]} ${year}`;
  return `${year}년 ${month}월`;
}

// Query server data for the current calState.year/month and render the grid
async function loadCalendar() {
  const request = (calState.request = (calState.request || 0) + 1);
  if (!calState.data) {
    $calGrid.innerHTML = `<div class="muted list-loading" style="grid-column: 1 / -1;">${t("달력을 불러오는 중입니다…")}</div>`;
  }
  try {
    const data = await invoke("get_calendar_data", {
      year: calState.year,
      month: calState.month,
    });
    if (request !== calState.request) return;
    calState.data = data;
    renderCalendar(data);
    if (calState.selectedDate) {
      await renderDayDetail(calState.selectedDate);
    }
  } catch (e) {
    $calGrid.innerHTML = `<div class="muted" style="grid-column: 1 / -1; padding: 20px; text-align: center;">${escapeHtml(t("캘린더 조회 실패: {e}", { e: String(e) }))}</div>`;
  }
}

// Number of days in the month (year, month is 1-12)
function daysInMonth(year, month) {
  return new Date(year, month, 0).getDate();
}

// (year, month, day) to a "YYYY-MM-DD" string (computed locally, no Date parsing)
function fmtDate(year, month, day) {
  return `${year}-${pad2(month)}-${pad2(day)}`;
}

// Column (0=Sun, 6=Sat) of the 1st of the given year and month, weeks starting on Sunday
function firstWeekdayIndex(year, month) {
  // The Date is built in the local time zone, but the weekday itself is unaffected by time zones
  return new Date(year, month - 1, 1).getDay();
}

function renderCalendar(data) {
  $calTitle.textContent = monthLabel(data.year, data.month);

  const year = data.year;
  const month = data.month;
  const dim = daysInMonth(year, month);
  const firstCol = firstWeekdayIndex(year, month);

  // Previous month for leading padding
  let prevYear = year;
  let prevMonth = month - 1;
  if (prevMonth < 1) {
    prevMonth = 12;
    prevYear = year - 1;
  }
  const prevDim = daysInMonth(prevYear, prevMonth);

  // Next month for trailing padding
  let nextYear = year;
  let nextMonth = month + 1;
  if (nextMonth > 12) {
    nextMonth = 1;
    nextYear = year + 1;
  }

  // 42 cells total (6 weeks x 7 days)
  const cells = [];
  for (let i = 0; i < firstCol; i++) {
    const day = prevDim - firstCol + 1 + i;
    cells.push({
      date: fmtDate(prevYear, prevMonth, day),
      day,
      otherMonth: true,
    });
  }
  for (let d = 1; d <= dim; d++) {
    cells.push({
      date: fmtDate(year, month, d),
      day: d,
      otherMonth: false,
    });
  }
  while (cells.length < 42) {
    const idx = cells.length - firstCol - dim + 1;
    cells.push({
      date: fmtDate(nextYear, nextMonth, idx),
      day: idx,
      otherMonth: true,
    });
  }

  const days = data.days || {};
  const today = data.today;
  const selected = calState.selectedDate;

  $calGrid.innerHTML = "";
  const frag = document.createDocumentFragment();
  for (const c of cells) {
    const cell = document.createElement("div");
    cell.className = "cal-day";
    if (c.otherMonth) cell.classList.add("other-month");
    if (c.date === today) cell.classList.add("today");
    if (c.date === selected && !c.otherMonth) cell.classList.add("selected");

    const dayNum = document.createElement("span");
    dayNum.className = "cal-day-num";
    dayNum.textContent = String(c.day);
    cell.appendChild(dayNum);

    if (!c.otherMonth) {
      const info = days[c.date];
      if (info && info.total_snapshots > 0) {
        cell.classList.add("has-activity");
        cell.appendChild(projectDayDots(info.projects || []));
      }
      cell.addEventListener("click", () => selectDate(c.date));
    }

    frag.appendChild(cell);
  }
  $calGrid.appendChild(frag);
}

function activityLevel(count) {
  if (count >= 5) return 3;
  if (count >= 2) return 2;
  return 1;
}

async function selectDate(date) {
  calState.selectedDate = date;
  // Update only the selection mark (no full reload needed)
  if (calState.data) renderCalendar(calState.data);
  // A date was just clicked, so expand the detail pane below automatically
  if ($dayDetail) $dayDetail.open = true;
  await renderDayDetail(date);
}

// 2026-12-08: Snapshot lists expanded in the home calendar day details ("date|project path").
const daySnapOpen = new Set();

async function renderDayDetail(date) {
  const request = (calState.dayRequest = (calState.dayRequest || 0) + 1);
  $dayDetailTitle.textContent = date;
  $dayDetailBody.innerHTML = `<p class="muted">${t("불러오는 중…")}</p>`;
  try {
    const list = await invoke("get_day_detail", { date });
    if (request !== calState.dayRequest) return;
    if (!Array.isArray(list) || list.length === 0) {
      $dayDetailBody.innerHTML = `<p class="muted">${t("그날은 활동 없음")}</p>`;
      return;
    }

    const frag = document.createDocumentFragment();
    for (const p of list) {
      const group = document.createElement("div");
      group.className = "day-proj-group";

      const name = document.createElement("div");
      name.className = "day-proj-name";
      name.append(projectDot(p.project_path), document.createTextNode(p.project_name));
      skipI18n(name);
      name.title = t("{project_path} — 클릭하여 프로젝트 열기", { project_path: p.project_path });
      name.addEventListener("click", () => showProject(p.project_path));
      group.appendChild(name);

      const det = document.createElement("details");
      det.className = "day-snap-details";
      // 2026-12-08: Collapsed by default; only lists the user expanded are re-expanded on redraw.
      const openKey = `${date}|${p.project_path}`;
      det.open = daySnapOpen.has(openKey);
      det.addEventListener("toggle", () => {
        if (det.open) daySnapOpen.add(openKey);
        else daySnapOpen.delete(openKey);
      });
      const sum = document.createElement("summary");
      sum.textContent = t("스냅샷 ({n})", { n: p.snapshots.length });
      det.appendChild(sum);

      const list2 = document.createElement("div");
      list2.className = "day-snap-list";

      for (const s of p.snapshots) {
        const row = document.createElement("div");
        row.className = "day-snap-row";
        const time = extractTime(s.timestamp);
        const changes = formatChangesInline(s);
        row.innerHTML = `
          <span class="day-snap-time">${escapeHtml(time)}</span>
          <span class="day-snap-note" data-i18n-skip>${s.note ? escapeHtml(noteText(s.note)) : '<span class="muted">—</span>'}</span>
          <span class="day-snap-changes">${changes}</span>
          <span class="day-snap-files">${tn("{n}개 파일", { n: s.file_count })}</span>
        `;
        list2.appendChild(row);
      }

      det.appendChild(list2);
      group.appendChild(det);
      frag.appendChild(group);
    }

    $dayDetailBody.innerHTML = "";
    $dayDetailBody.appendChild(frag);
  } catch (e) {
    $dayDetailBody.innerHTML = `<p class="muted">${escapeHtml(t("상세 조회 실패: {e}", { e: String(e) }))}</p>`;
  }
}

// Extract only the time from "2026-11-12T15:42:03+09:00" or "2026-11-12 15:42:03"
function extractTime(ts) {
  if (!ts) return "";
  const s = String(ts);
  const mT = s.match(/T(\d{2}:\d{2}:\d{2})/);
  if (mT) return mT[1];
  const mS = s.match(/\s(\d{2}:\d{2}:\d{2})/);
  if (mS) return mS[1];
  return s;
}

function formatChangesInline(s) {
  const c = s.created || 0;
  const m = s.modified || 0;
  const d = s.deleted || 0;
  if (c + m + d === 0) return '<span class="muted">—</span>';
  const parts = [];
  if (c) parts.push(`<span class="ch-created">+${c}</span>`);
  if (m) parts.push(`<span class="ch-modified">~${m}</span>`);
  if (d) parts.push(`<span class="ch-deleted">-${d}</span>`);
  return parts.join(" ");
}

async function gotoPrevMonth() {
  calState.month -= 1;
  if (calState.month < 1) {
    calState.month = 12;
    calState.year -= 1;
  }
  await loadCalendar();
}

async function gotoNextMonth() {
  calState.month += 1;
  if (calState.month > 12) {
    calState.month = 1;
    calState.year += 1;
  }
  await loadCalendar();
}

async function gotoToday() {
  try {
    const n = await invoke("now");
    const [y, m] = n.date.split("-").map((x) => parseInt(x, 10));
    calState.year = y;
    calState.month = m;
    calState.today = n.date;
    calState.selectedDate = n.date;
    await loadCalendar();
  } catch (e) {
    toast(t("오늘 조회 실패: {e}", { e }), true);
  }
}

async function initCalendar() {
  try {
    const n = await invoke("now");
    const [y, m] = n.date.split("-").map((x) => parseInt(x, 10));
    calState.year = y;
    calState.month = m;
    calState.today = n.date;
    calState.selectedDate = n.date;
    await loadCalendar();
  } catch (e) {
    // Missing now is not fatal: fall back to local
    const d = new Date();
    calState.year = d.getFullYear();
    calState.month = d.getMonth() + 1;
    calState.today = fmtDate(calState.year, calState.month, d.getDate());
    calState.selectedDate = calState.today;
    await loadCalendar();
  }
}

// 2026-12-08: Left in the tray past midnight, the screen's today stays on the previous day, so the date is checked periodically and when the window becomes visible again.
const DATE_CHECK_INTERVAL_MS = 60 * 1000;

async function checkDateRollover() {
  if (!calState.today) return;
  let n;
  try {
    n = await invoke("now");
  } catch (_) {
    return;
  }
  if (!n || !n.date || n.date === calState.today) return;
  const prev = calState.today;
  const prevYm = prev.slice(0, 7);
  calState.today = n.date;
  // 2026-12-08: Moves to the new date only if the previous day was being viewed; another month or day stays as is.
  if (`${calState.year}-${String(calState.month).padStart(2, "0")}` === prevYm) {
    const [y, m] = n.date.split("-").map((x) => parseInt(x, 10));
    calState.year = y;
    calState.month = m;
  }
  if (!calState.selectedDate || calState.selectedDate === prev) {
    calState.selectedDate = n.date;
  }
  if (state.view === "home") {
    await loadCalendar();
  } else if (state.view === "project" && state.selectedPath) {
    await loadProjectDetail(state.selectedPath);
  }
}

setInterval(checkDateRollover, DATE_CHECK_INTERVAL_MS);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) checkDateRollover();
});
window.addEventListener("focus", checkDateRollover);

// ---- Event binding ----

document.getElementById("btn-add").addEventListener("click", addProject);
document.getElementById("btn-refresh").addEventListener("click", refreshProjects);
document.getElementById("btn-snap").addEventListener("click", manualSnap);
document.getElementById("btn-unregister").addEventListener("click", unregister);

$navHome.addEventListener("click", () => {
  showHome();
  loadCalendar();
});
$btnBackHome.addEventListener("click", () => {
  showHome();
  loadCalendar();
});
$calPrev.addEventListener("click", gotoPrevMonth);
$calNext.addEventListener("click", gotoNextMonth);
$calToday.addEventListener("click", gotoToday);

$btnDiffClose.addEventListener("click", closeDiff);
$btnDiffExplorer.addEventListener("click", openInExplorer);
$btnDiffFolder.addEventListener("click", openFolder);
$diffModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.close === "1") closeDiff();
});

// Event dialog
$btnEventSave.addEventListener("click", saveEventModal);
$btnEventDelete.addEventListener("click", deleteEventModal);
$eventModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.closeEvent === "1") closeEventModal();
});
document.getElementById("btn-event-cancel").addEventListener("click", closeEventModal);
document.getElementById("btn-event-cancel2").addEventListener("click", closeEventModal);

// Date settings dialog
$btnDatesSave.addEventListener("click", saveDatesModal);
$datesModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.closeDates === "1") closeDatesModal();
});
document.getElementById("btn-dates-cancel").addEventListener("click", closeDatesModal);
document.getElementById("btn-dates-cancel2").addEventListener("click", closeDatesModal);

// Alias dialog
$btnRenameSave.addEventListener("click", saveRenameModal);
$renameModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.closeRename === "1") closeRenameModal();
});
document.getElementById("btn-rename-cancel").addEventListener("click", closeRenameModal);
document.getElementById("btn-rename-cancel2").addEventListener("click", closeRenameModal);
$renameInput.addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    saveRenameModal();
  }
});

// Project calendar navigation + add event / settings buttons
$projCalPrev.addEventListener("click", projCalPrev);
$projCalNext.addEventListener("click", projCalNext);
$projCalToday.addEventListener("click", projCalToday);
$projCalCollect.addEventListener("click", toggleCollect);
$btnAddEvent.addEventListener("click", () => openEventModal(null));
$btnSetDates.addEventListener("click", openDatesModal);

// ---- Settings dialog (central storage) ----

const settingsModalState = { open: false };
const $settingsModal = document.getElementById("settings-modal");
const $settingsCentralRoot = document.getElementById("settings-central-root");
const $settingsCentralStatus = document.getElementById("settings-central-status");
const $settingsMigrationBlock = document.getElementById("settings-migration-block");
const $settingsLegacyCount = document.getElementById("settings-legacy-count");
const $settingsCentralList = document.getElementById("settings-central-list");
const $btnSettingsPickCentral = document.getElementById("btn-settings-pick-central");
const $btnSettingsClearCentral = document.getElementById("btn-settings-clear-central");
const $btnSettingsMigrate = document.getElementById("btn-settings-migrate");
const $btnSettingsScanCentral = document.getElementById("btn-settings-scan-central");

async function openSettingsModal() {
  settingsModalState.open = true;
  $settingsModal.classList.remove("hidden");
  $settingsModal.setAttribute("aria-hidden", "false");
  await refreshSettingsView(true);
}

function closeSettingsModal() {
  if (!settingsModalState.open) return;
  settingsModalState.open = false;
  $settingsModal.classList.add("hidden");
  $settingsModal.setAttribute("aria-hidden", "true");
}

const $settingsAutostart = document.getElementById("settings-autostart");

async function refreshAutostart() {
  $settingsAutostart.disabled = true;
  $settingsAutostart.checked = false;
  try {
    $settingsAutostart.checked = await invoke("get_autostart");
    $settingsAutostart.disabled = false;
  } catch (e) {
    toast(t("자동 실행 설정 조회 실패: {e}", { e }), true);
  }
}

async function changeAutostart() {
  const enabled = $settingsAutostart.checked;
  $settingsAutostart.disabled = true;
  try {
    const actual = await invoke("set_autostart", { enabled });
    toast(actual ? t("윈도우 시작 시 자동 실행 켜짐") : t("윈도우 시작 시 자동 실행 꺼짐"));
  } catch (e) {
    toast(t("자동 실행 설정 실패: {e}", { e }), true);
  }
  // Show the actual Windows setting even on failure or partial change.
  await refreshAutostart();
}

$settingsAutostart.addEventListener("change", changeAutostart);

const $settingsNotify = document.getElementById("settings-notify");

document.getElementById("btn-notify-test").addEventListener("click", async () => {
  try {
    await invoke("test_notify");
    toast(t("알림을 보냈습니다. 화면 오른쪽 아래를 확인하세요"));
  } catch (e) {
    alert(t("알림을 띄우지 못했습니다.\n\n{e}", { e }));
  }
});

const $settingsSnapshotNotify = document.getElementById("settings-snapshot-notify");

async function refreshNotify() {
  try {
    $settingsNotify.checked = await invoke("get_notify_enabled");
  } catch (_) {
    $settingsNotify.checked = true;
  }
  try {
    $settingsSnapshotNotify.value = await invoke("get_snapshot_notify");
  } catch (_) {
    $settingsSnapshotNotify.value = "always";
  }
  $settingsSnapshotNotify.disabled = !$settingsNotify.checked;
}

$settingsSnapshotNotify.addEventListener("change", async () => {
  const labels = { always: t("저장할 때마다"), slow: t("오래 걸릴 때만"), off: t("받지 않음") };
  try {
    await invoke("set_snapshot_notify", { mode: $settingsSnapshotNotify.value });
    toast(t("스냅샷 알림: {v}", { v: labels[$settingsSnapshotNotify.value] }));
  } catch (e) {
    toast(t("알림 설정 실패: {e}", { e }), true);
    await refreshNotify();
  }
});

$settingsNotify.addEventListener("change", async () => {
  try {
    await invoke("set_notify_enabled", { enabled: $settingsNotify.checked });
    toast($settingsNotify.checked ? t("윈도우 알림 켜짐") : t("윈도우 알림 꺼짐"));
    $settingsSnapshotNotify.disabled = !$settingsNotify.checked;
  } catch (e) {
    toast(t("알림 설정 실패: {e}", { e }), true);
    await refreshNotify();
  }
});

/** `first` means the settings dialog was just opened. Otherwise values being typed are not cleared. */
async function refreshSettingsView(first = false) {
  if (first) await refreshLockSettings();
  await refreshStartupSetting();
  await refreshAutostart();
  await refreshNotify();
  await refreshStoreBackup(first);
  $settingsCentralRoot.value = "";
  $settingsCentralStatus.textContent = t("조회 중…");
  $settingsMigrationBlock.classList.add("hidden");
  $settingsCentralList.innerHTML = "";
  $btnSettingsScanCentral.disabled = true;
  try {
    const cfg = await invoke("get_central_config");
    if (cfg.is_configured && cfg.central_root) {
      $settingsCentralRoot.value = displayPath(cfg.central_root);
      $settingsCentralStatus.textContent = t("지정됨. 신규 프로젝트는 중앙 보관소에 저장됩니다.");
      $btnSettingsScanCentral.disabled = false;
    } else {
      $settingsCentralRoot.value = "";
      $settingsCentralStatus.textContent = t("미지정 — 신규 프로젝트는 각 폴더의 .foldersvn/ 에 저장됩니다.");
    }
    const summary = await invoke("count_projects_by_mode");
    if (summary.legacy_count > 0 && cfg.is_configured) {
      $settingsMigrationBlock.classList.remove("hidden");
      $settingsLegacyCount.textContent = String(summary.legacy_count);
    } else {
      $settingsMigrationBlock.classList.add("hidden");
    }
  } catch (e) {
    $settingsCentralStatus.textContent = t("설정 조회 실패: {e}", { e });
  }
  // Also refresh the restore protection list of the selected project
  await renderGuardList();
}

async function renderGuardList() {
  const $list = document.getElementById("settings-guard-list");
  if (!$list) return;
  if (!state.selectedPath) {
    $list.innerHTML =
      `<p class="muted">${t("프로젝트를 선택한 뒤 설정을 열면 목록이 표시됩니다.")}</p>`;
    return;
  }
  try {
    const entries = await invoke("list_guards", {
      projectPath: state.selectedPath,
    });
    if (!entries || entries.length === 0) {
      $list.innerHTML = `<p class="muted">${t("등록된 보호 항목이 없습니다. 아래에 경로를 입력하거나, 롤백 확인 창에서 각 파일의 \"보호\" 버튼으로 등록할 수 있습니다.")}</p>`;
      return;
    }
    const kindText = { file: t("파일"), folder: t("폴더") };
    const rows = entries
      .map((e) => {
        const reason = e.reason
          ? `<span class="guard-item-reason" title="${escapeHtml(e.reason)}">${escapeHtml(e.reason)}</span>`
          : "";
        return `<div class="guard-item">
          <span class="guard-item-kind guard-item-kind-${e.kind}">${kindText[e.kind] || e.kind}</span>
          <span class="guard-item-path" title="${escapeHtml(e.path)}" data-i18n-skip>${escapeHtml(e.path)}</span>
          ${reason}
          <button class="guard-item-remove" data-path="${escapeHtml(e.path)}" type="button">${t("해제")}</button>
        </div>`;
      })
      .join("");
    $list.innerHTML = rows;
  } catch (e) {
    $list.innerHTML = `<p class="muted">${escapeHtml(t("보호 목록 조회 실패: {e}", { e: String(e) }))}</p>`;
  }
}

async function addGuardFromSettings(kind) {
  if (!state.selectedPath) {
    toast(t("프로젝트가 선택되지 않았습니다"), true);
    return;
  }
  const $input = document.getElementById("settings-guard-input");
  const path = ($input.value || "").trim();
  if (!path) {
    toast(kind === "file" ? t("파일 경로를 입력하세요") : t("폴더 경로를 입력하세요"), true);
    return;
  }
  try {
    await invoke("add_guard", {
      projectPath: state.selectedPath,
      path,
      kind,
      reason: null,
    });
    $input.value = "";
    toast(kind === "file" ? t("파일 보호 등록됨: {path}", { path }) : t("폴더 보호 등록됨: {path}", { path }));
    await renderGuardList();
  } catch (e) {
    toast(t("보호 등록 실패: {e}", { e }), true);
  }
}

async function removeGuardFromSettings(path) {
  if (!state.selectedPath) return;
  try {
    await invoke("remove_guard", {
      projectPath: state.selectedPath,
      path,
    });
    toast(t("보호 해제됨: {path}", { path }));
    await renderGuardList();
  } catch (e) {
    toast(t("보호 해제 실패: {e}", { e }), true);
  }
}

const centralChangeState = { open: false, busy: false, path: null, moveBlocked: false };
const $centralChangeModal = document.getElementById("central-change-modal");
const $btnCentralChangeCancel = document.getElementById("btn-central-change-cancel");
const $btnCentralChangeFresh = document.getElementById("btn-central-change-fresh");
const $btnCentralChangeMove = document.getElementById("btn-central-change-move");
const $centralChangeProgress = document.getElementById("central-change-progress");

function formatBytes(bytes) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${unit === 0 ? Math.round(value) : value.toFixed(1)} ${units[unit]}`;
}

function setCentralChangeBusy(busy) {
  centralChangeState.busy = busy;
  $btnCentralChangeCancel.disabled = busy;
  $btnCentralChangeFresh.disabled = busy;
  $btnCentralChangeMove.disabled = busy || centralChangeState.moveBlocked;
}

function openCentralChange(preview) {
  centralChangeState.open = true;
  centralChangeState.path = preview.path;
  centralChangeState.moveBlocked = Boolean(preview.move_blocked);
  document.getElementById("central-change-path").textContent = t("새 보관소: {path}", { path: preview.path });

  const free = preview.free_bytes == null ? t("확인 불가") : formatBytes(preview.free_bytes);
  const required = preview.required_bytes > 0
    ? t("필요 공간 {size}", { size: formatBytes(preview.required_bytes) })
    : t("같은 드라이브라 추가 공간 불필요");
  document.getElementById("central-change-capacity").textContent = preview.move_count > 0
    ? t("프로젝트 {move_count}개, 데이터 {size} / {required} / 여유 공간 {free}", { move_count: preview.move_count, size: formatBytes(preview.total_bytes), required, free })
    : "";

  const reasons = [];
  if (preview.move_blocked) reasons.push(t("이동 불가: {move_blocked}", { move_blocked: preview.move_blocked }));
  if (preview.broken_paths.length > 0) {
    reasons.push(t("기존 데이터를 찾을 수 없어 이동에서 제외: {v}", { v: preview.broken_paths.join(", ") }));
  }
  const $blocked = document.getElementById("central-change-blocked");
  $blocked.textContent = reasons.join("\n");
  $blocked.classList.toggle("hidden", reasons.length === 0);

  document.getElementById("central-change-restart").textContent =
    t("첫 스냅샷을 만들 프로젝트: {restart_count}개", { restart_count: preview.restart_count });
  $centralChangeProgress.classList.add("hidden");
  setCentralChangeBusy(false);
  $centralChangeModal.classList.remove("hidden");
  $centralChangeModal.setAttribute("aria-hidden", "false");
  $btnCentralChangeCancel.focus();
}

function closeCentralChange() {
  if (centralChangeState.busy) return;
  centralChangeState.open = false;
  centralChangeState.path = null;
  $centralChangeModal.classList.add("hidden");
  $centralChangeModal.setAttribute("aria-hidden", "true");
}

async function pickCentralFolder() {
  $btnSettingsPickCentral.disabled = true;
  try {
    const picked = await invoke("pick_central_folder");
    if (!picked) return;
    // If a moved storage folder was chosen, link it to the existing history instead of starting fresh.
    const plan = await invoke("preview_reconnect", { path: picked });
    if (plan.projects.length > 0) {
      showReconnect(plan);
      return;
    }
    const preview = await invoke("preview_central_change", { path: picked });
    if (preview.same_path) {
      await applyCentralChange(preview.path, "fresh");
    } else if (preview.needs_choice) {
      openCentralChange(preview);
    } else {
      await applyCentralChange(preview.path, "fresh");
    }
  } catch (e) {
    alert(t("중앙 보관소를 변경할 수 없습니다.\n\n{e}", { e }));
  } finally {
    $btnSettingsPickCentral.disabled = false;
  }
}

async function applyCentralChange(path, mode) {
  const out = await invoke("set_central_root", { path, mode });
  if (out.mode === "noop") {
    toast(t("같은 보관소입니다"));
  } else if (out.mode === "move") {
    toast(t("보관소 이동 완료 ({processed}개)", { processed: out.processed }));
  } else if (out.processed > 0) {
    toast(t("새 보관소에서 시작됨 (첫 스냅샷 {processed}개)", { processed: out.processed }));
  } else {
    toast(t("중앙 보관소 지정됨"));
  }
  const notes = [];
  if (out.failed.length > 0) {
    notes.push(t("처리하지 못한 프로젝트 (기존 연결 유지):\n{v}", { v: out.failed.join("\n") }));
  }
  if (out.leftovers.length > 0) {
    notes.push(t("이동은 끝났지만 지우지 못한 원본 폴더:\n{v}", { v: out.leftovers.join("\n") }));
  }
  if (notes.length > 0) alert(notes.join("\n\n"));
  await refreshSettingsView();
  await refreshProjects();
  if (state.selectedPath) await selectProject(state.selectedPath);
}

/** Notifies and returns true if a storage folder backup is running. Storage folder changes wait for it to finish. */
function blockedByStoreBackup() {
  if (!(backupState.view && backupState.view.running)) return false;
  alert(t("보관소 백업 중입니다. 백업이 끝나거나 멈춘 뒤 다시 시도하세요."));
  return true;
}

async function confirmCentralChange(mode) {
  if (centralChangeState.busy || !centralChangeState.path) return;
  if (blockedByStoreBackup()) return;
  const path = centralChangeState.path;
  setCentralChangeBusy(true);
  $centralChangeProgress.textContent = mode === "move"
    ? t("데이터를 이동하는 중입니다. 끝날 때까지 앱을 종료할 수 없습니다.")
    : t("첫 스냅샷을 만드는 중입니다. 끝날 때까지 앱을 종료할 수 없습니다.");
  $centralChangeProgress.classList.remove("hidden");
  try {
    await applyCentralChange(path, mode);
  } catch (e) {
    alert(t("중앙 보관소 변경 실패\n\n{e}", { e }));
  } finally {
    setCentralChangeBusy(false);
    closeCentralChange();
  }
}

$btnCentralChangeCancel.addEventListener("click", closeCentralChange);
$btnCentralChangeFresh.addEventListener("click", () => confirmCentralChange("fresh"));
$btnCentralChangeMove.addEventListener("click", () => confirmCentralChange("move"));

async function clearCentralFolder() {
  if (!confirm(t("중앙 보관소 지정을 해제합니다. 이미 중앙 모드로 전환된 프로젝트들은 그대로 유지됩니다. 계속할까요?"))) {
    return;
  }
  try {
    await invoke("clear_central_root");
    toast(t("중앙 보관소 지정 해제됨"));
    await refreshSettingsView();
  } catch (e) {
    toast(t("해제 실패: {e}", { e }), true);
  }
}

async function migrateAllToCentral() {
  if (blockedByStoreBackup()) return;
  if (!confirm(t("등록된 레거시 프로젝트들의 .foldersvn/ 데이터를 전부 중앙 보관소로 옮깁니다.\n(원본 .foldersvn/ 는 이동 후 삭제되며, 각 프로젝트 루트에 .foldersvn-link 가 생성됩니다.)\n\n진행할까요?"))) {
    return;
  }
  $btnSettingsMigrate.disabled = true;
  $btnSettingsMigrate.textContent = t("이전 중…");
  try {
    const items = await invoke("migrate_all_to_central");
    const ok = items.filter((x) => !x.skipped && !x.error).length;
    const skipped = items.filter((x) => x.skipped).length;
    const failed = items.filter((x) => x.error).length;
    const errors = items.filter((x) => x.error).map((x) => `${x.project_path}: ${x.error}`).join("\n");
    toast(t("이전 완료: 성공 {ok}, 건너뜀 {skipped}, 실패 {failed}", { ok, skipped, failed }));
    if (errors) alert(t("일부 실패:\n") + errors);
    await refreshSettingsView();
    await refreshProjects();
  } catch (e) {
    toast(t("일괄 이전 실패: {e}", { e }), true);
  } finally {
    $btnSettingsMigrate.disabled = false;
    $btnSettingsMigrate.textContent = t("중앙 보관소로 이전");
  }
}

async function scanCentralProjects() {
  $btnSettingsScanCentral.disabled = true;
  try {
    const list = await invoke("scan_central_projects_cmd");
    renderCentralList(list);
  } catch (e) {
    toast(t("스캔 실패: {e}", { e }), true);
  } finally {
    $btnSettingsScanCentral.disabled = false;
  }
}

function renderCentralList(list) {
  $settingsCentralList.innerHTML = "";
  if (!list || list.length === 0) {
    $settingsCentralList.textContent = t("보관소에 등록된 프로젝트가 없습니다.");
    return;
  }
  for (const p of list) {
    const row = document.createElement("div");
    row.className = "central-row";
    const meta = document.createElement("div");
    meta.className = "central-row-meta";
    const name = document.createElement("div");
    name.className = "central-row-name";
    name.textContent = p.display_name;
    const sub = document.createElement("div");
    sub.className = "muted central-row-sub";
    const status = p.locally_linked
      ? t("이 PC 에 연결됨")
      : p.exists_locally
      ? t("원본 폴더 존재(미연결)")
      : t("원본 폴더 없음");
    sub.textContent = `${displayPath(p.source_path)} · ${status}`;
    meta.appendChild(name);
    meta.appendChild(sub);
    row.appendChild(meta);

    const btn = document.createElement("button");
    btn.className = "ghost-sm";
    btn.type = "button";
    btn.textContent = t("회차 조립");
    btn.addEventListener("click", () => openAssemble({ central: p.id }, p.display_name));
    row.appendChild(btn);

    $settingsCentralList.appendChild(row);
  }
}

$settingsModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.closeSettings === "1") closeSettingsModal();
});
document.getElementById("btn-settings").addEventListener("click", openSettingsModal);
document.getElementById("btn-settings-cancel").addEventListener("click", closeSettingsModal);
document.getElementById("btn-settings-close2").addEventListener("click", closeSettingsModal);

// Restore protection (settings section)
document
  .getElementById("btn-settings-guard-add-file")
  .addEventListener("click", () => addGuardFromSettings("file"));
document
  .getElementById("btn-settings-guard-add-folder")
  .addEventListener("click", () => addGuardFromSettings("folder"));
document
  .getElementById("settings-guard-input")
  .addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      addGuardFromSettings("file");
    }
  });
document.getElementById("settings-guard-list").addEventListener("click", (e) => {
  const t = e.target;
  if (t && t.classList && t.classList.contains("guard-item-remove")) {
    const path = t.dataset.path;
    if (path) removeGuardFromSettings(path);
  }
});
$btnSettingsPickCentral.addEventListener("click", pickCentralFolder);
$btnSettingsClearCentral.addEventListener("click", clearCentralFolder);
$btnSettingsMigrate.addEventListener("click", migrateAllToCentral);
$btnSettingsScanCentral.addEventListener("click", scanCentralProjects);

document.getElementById("btn-settings-reset").addEventListener("click", async () => {
  if (!confirm(t("중앙 보관소 지정을 완전히 해제합니다. 보관소 폴더 자체와 등록된 프로젝트는 그대로 유지됩니다. 계속할까요?"))) return;
  try {
    await invoke("clear_central_root");
    toast(t("중앙 보관소 지정 해제됨"));
    await refreshSettingsView();
    await refreshProjects();
  } catch (e) {
    toast(t("초기화 실패: {e}", { e }), true);
  }
});

document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (prevHistoryState.open) { closePreviousHistory(undefined); return; }
  if (!$taskPopup.classList.contains("hidden")) { minimizeTasks(); return; }
  if (centralChangeState.open) { closeCentralChange(); return; }
  if (ctxMenuEl) { closeCtxMenu(); return; }
  if (noteState.open) { closeNoteModal(); return; }
  if (aboutOpen()) { closeAbout(); return; }
  if (unregisterState.open) { closeUnregister(); return; }
  if (srcMoveState.open) { closeSourceMove(); return; }
  if (renameModalState.open) { closeRenameModal(); return; }
  if (eventModalState.open) { closeEventModal(); return; }
  if (datesModalState.open) { closeDatesModal(); return; }
  if (storeState.open) { closeStore(); return; }
  if (assembleState.open) { closeAssemble(); return; }
  if (storageState.open) { closeStorage(); return; }
  if (scopeState.open) { closeScope(); return; }
  if (rollbackModalState.open) { closeRollbackModal(); return; }
  if (settingsModalState.open) { closeSettingsModal(); return; }
  if (diffState.open) { closeDiff(); return; }
});

// ---- Task popup ----

const $taskPopup = document.getElementById("task-popup");
const $taskPopupList = document.getElementById("task-popup-list");
const $taskMiniList = document.getElementById("task-mini-list");
const $btnTaskMinimize = document.getElementById("btn-task-minimize");
const tasks = new Map();
const TASK_SHOW_DELAY = 400; // Tasks that finish quickly are not shown.
const TASK_PHASES = {
  count: t("스캔 중"),
  check: t("회차 확인 중"),
  scan: t("스냅샷 저장 중"),
  mirror: t("탐색기용 복사본 만드는 중"),
  verify: t("백업 데이터 검사 중"),
  restore: t("복원 중"),
  assemble: t("조각을 맞추는 중입니다"),
  clean: t("백업 데이터 정리 중"),
  move: t("이동 중"),
  tidy: t("옛 위치 정리 중"),
  backup: t("보관소 복사 중"),
};

function createTaskRow(p) {
  const row = document.createElement("div");
  row.className = "task-row";
  const make = (tag, cls) => {
    const el = document.createElement(tag);
    el.className = cls;
    row.append(el);
    return el;
  };
  const title = make("div", "task-title");
  title.textContent = p.title;
  const phase = make("div", "task-phase");
  const file = make("div", "task-file muted");
  const bar = make("progress", "task-bar");
  bar.max = 100;
  bar.setAttribute("aria-label", p.title);
  const detail = make("div", "task-detail");
  const task = { row, phase, file, bar, detail, mini: p.background, visible: false };
  // Clicking a minimized task shows it large again.
  const expand = make("button", "task-expand ghost-sm");
  expand.type = "button";
  expand.textContent = t("크게 보기");
  expand.addEventListener("click", () => {
    task.mini = false;
    renderTasks();
  });
  task.timer = setTimeout(() => {
    task.visible = true;
    renderTasks();
  }, TASK_SHOW_DELAY);
  return task;
}

function renderTasks() {
  let popup = 0;
  for (const task of tasks.values()) {
    if (!task.visible) continue;
    const parent = task.mini ? $taskMiniList : $taskPopupList;
    if (task.row.parentElement !== parent) parent.append(task.row);
    if (!task.mini) popup += 1;
  }
  const wasHidden = $taskPopup.classList.contains("hidden");
  $taskPopup.classList.toggle("hidden", popup === 0);
  $taskPopup.setAttribute("aria-hidden", String(popup === 0));
  if (wasHidden && popup > 0) $btnTaskMinimize.focus();
}

function minimizeTasks() {
  for (const task of tasks.values()) task.mini = true;
  renderTasks();
}

$btnTaskMinimize.addEventListener("click", minimizeTasks);

listen("task-progress", (evt) => {
  const p = evt.payload;
  if (!tasks.has(p.id)) tasks.set(p.id, createTaskRow(p));
  const { phase, file, bar, detail } = tasks.get(p.id);
  // Change checks and restore preparation go through the same stages, so use a name for the whole task.
  // 2026-12-08: The backend sends the task title in the UI language. Match both Korean and English words.
  phase.textContent = p.phase === "scan" && !/스냅샷|재등록|보관소|(?:first|manual) snapshot|storage/i.test(p.title)
    ? t("파일 확인 중")
    : TASK_PHASES[p.phase];
  if (p.file) {
    file.textContent = p.file.replaceAll("/", "\\");
    file.title = file.textContent;
  }

  if (p.phase === "count") {
    bar.removeAttribute("value"); // No percentage is shown until the total size is known.
    detail.textContent = t("파일 {files}개 · 용량 {size}", { files: p.files.toLocaleString(), size: formatBytes(p.bytes) });
    return;
  }
  // When the total size is known, compute by size so large files track real progress.
  let ratio = 1;
  if (p.total_bytes > 0) ratio = p.bytes / p.total_bytes;
  else if (p.total_files > 0) ratio = p.files / p.total_files;
  const percent = Math.floor(ratio * 100);
  const size = p.total_bytes > 0
    ? `${formatBytes(p.bytes)} / ${formatBytes(p.total_bytes)}`
    : formatBytes(p.bytes);
  bar.value = percent;
  if (p.phase === "check") {
    detail.textContent = t("회차 {files} / {total_files}개 · {percent}%", { files: p.files.toLocaleString(), total_files: p.total_files.toLocaleString(), percent });
    return;
  }
  detail.textContent =
    t("파일 {files} / {total_files}개 · 용량 {size} · {percent}%", { files: p.files.toLocaleString(), total_files: p.total_files.toLocaleString(), size, percent });
});

listen("task-finished", (evt) => {
  const task = tasks.get(evt.payload);
  if (!task) return;
  clearTimeout(task.timer);
  task.row.remove();
  tasks.delete(evt.payload);
  renderTasks();
});

// 2026-12-10: Shows a notice from pressing quit until the app exits.
listen("app-quitting", () => {
  toast(t("종료합니다. 진행 중인 작업이 있으면 끝난 뒤 자동으로 종료됩니다."));
});

listen("quit-blocked", () => {
  toast(t("진행 중인 작업이 끝난 뒤 종료할 수 있습니다"), true);
});

listen("backup-status-changed", async () => {
  await refreshBackupFailures();
  // If a storage folder disappeared or came back while running, update the project list too.
  if (await checkMissingStore()) await refreshProjects();
});

listen("snapshot-created", async (evt) => {
  const [path, id] = evt.payload;
  const name = path.split(/[\\/]/).pop();
  toast(t("자동 스냅샷 #{id} · {name}", { id, name }));
  scheduleSnapshotRefresh(path);
});

listen("project-checked", (evt) => {
  scheduleSnapshotRefresh(evt.payload.project_path);
});

const snapshotRefresh = { paths: new Set(), timer: null };

function scheduleSnapshotRefresh(path) {
  snapshotRefresh.paths.add(path);
  clearTimeout(snapshotRefresh.timer);
  snapshotRefresh.timer = setTimeout(async () => {
    const paths = [...snapshotRefresh.paths];
    snapshotRefresh.paths.clear();
    await refreshProjects({ only: paths });
    if (state.view === "home") {
      await loadCalendar();
    } else if (state.view === "project" && paths.includes(state.selectedPath)) {
      await loadProjectDetail(state.selectedPath);
    }
  }, 800);
}

// ---- Initial confirmation / backup excludes ----

const $scopeModal = document.getElementById("scope-modal");
const $scopeSelect = document.getElementById("scope-select");
const $scopeReview = document.getElementById("scope-review");
const $scopeNotice = document.getElementById("scope-notice");
const $scopeList = document.getElementById("scope-list");
const $scopeTotal = document.getElementById("scope-total");
const $btnScopeNext = document.getElementById("btn-scope-next");
const $btnScopeBack = document.getElementById("btn-scope-back");
const SCOPE_MAX_ROWS = 500;

const scopeState = {
  open: false,
  busy: false,
  loading: false,
  request: 0,
  path: null,
  awaiting: false,
  root: null,
  expanded: new Set(), // expanded folder paths
  excluded: new Map(), // lowercase path → path to save
  plan: null,
};

function buildScopeTree(files) {
  const node = (name, path, parent) => ({
    name, path, parent, size: 0, files: 0, missing: 0, children: null,
  });
  const root = node(t("전체"), "", null);
  root.children = new Map();
  for (const file of files) {
    const parts = file.path.split("/");
    let current = root;
    for (let depth = 0; ; depth += 1) {
      current.size += file.size;
      current.files += 1;
      if (file.missing) current.missing += 1;
      if (depth === parts.length) break;
      if (!current.children) current.children = new Map();
      const name = parts[depth];
      if (!current.children.has(name)) {
        current.children.set(name, node(name, parts.slice(0, depth + 1).join("/"), current));
      }
      current = current.children.get(name);
    }
  }
  return root;
}

// Exclude rules: a path means "exclude"; a path prefixed with INCLUDE_PREFIX means "exception (backup) inside an excluded folder".
// The nearest ancestor rule applies. Same rule as the backend PathFilter.
const INCLUDE_PREFIX = "|";

/** Rule attached directly to this item: "ex", "in" or null. */
function scopeOwnRule(node) {
  if (!node || !node.path) return null;
  const key = node.path.toLowerCase();
  if (scopeState.excluded.has(key)) return "ex";
  if (scopeState.excluded.has(INCLUDE_PREFIX + key)) return "in";
  return null;
}

function isScopeExcluded(node) {
  for (let n = node; n && n.path; n = n.parent) {
    const rule = scopeOwnRule(n);
    if (rule) return rule === "ex";
  }
  return false;
}

/** Counts excluded files and size under each item in one pass. Recounting per row is slow on large folders. */
function scopeExcludedStats(root) {
  const stats = new Map();
  const visit = (node, inherited) => {
    const rule = scopeOwnRule(node);
    const excluded = rule ? rule === "ex" : inherited;
    let files = 0;
    let size = 0;
    if (!node.children) {
      if (excluded) { files = node.files; size = node.size; }
    } else {
      for (const child of node.children.values()) {
        const part = visit(child, excluded);
        files += part.files;
        size += part.size;
      }
    }
    const part = { files, size };
    stats.set(node, part);
    return part;
  };
  visit(root, false);
  return stats;
}

function setScopeIncluded(node, included) {
  const key = node.path.toLowerCase();
  // Drop rules on the changed item and inside it, and add a new rule only if it differs from the ancestor rule.
  for (const other of [...scopeState.excluded.keys()]) {
    const body = other.startsWith(INCLUDE_PREFIX) ? other.slice(1) : other;
    if (body === key || body.startsWith(`${key}/`)) scopeState.excluded.delete(other);
  }
  const inherited = isScopeExcluded(node.parent);
  if (included && inherited) scopeState.excluded.set(INCLUDE_PREFIX + key, INCLUDE_PREFIX + node.path);
  if (!included && !inherited) scopeState.excluded.set(key, node.path);
}

function scopeElement(tag, className, text) {
  const el = document.createElement(tag);
  el.className = className;
  el.textContent = text;
  return el;
}

/** Description column: the kind known from the name and whether it can be dropped. Unknown items stay blank. */
function scopeDescription(item) {
  const isFolder = Boolean(item.children);
  const suggestion = suggestionFor(item.path, isFolder);
  // The same mark is not repeated for each child of a suggested folder.
  if (suggestion && (suggestion.folder === null || suggestion.folder === item.path)) return suggestionChip(suggestion);
  if (suggestion) return null;
  const hint = isFolder ? SCOPE_FOLDER_HINTS[item.name.toLowerCase()] : null;
  return hint ? scopeElement("span", "suggest-chip suggest-info", hint) : null;
}

// Common source folder names. Shows only what they are, not whether they can be dropped.
const SCOPE_FOLDER_HINTS = {
  src: t("소스 코드"),
  app: t("소스 코드"),
  lib: t("라이브러리 코드"),
  components: t("화면 구성 코드"),
  pages: t("화면 코드"),
  public: t("공개 파일·이미지"),
  static: t("공개 파일·이미지"),
  assets: t("이미지·리소스"),
  resources: t("리소스"),
  docs: t("문서"),
  doc: t("문서"),
  scripts: t("스크립트"),
  test: t("테스트 코드"),
  tests: t("테스트 코드"),
  config: t("설정"),
  conf: t("설정"),
  data: t("자료"),
  sql: t("DB 스크립트"),
  migrations: t("DB 변경 기록"),
  electron: t("데스크톱 앱 코드"),
  ".github": t("GitHub 설정"),
  ".vscode": t("편집기 설정"),
};

function renderScope() {
  const { root } = scopeState;
  const stats = scopeExcludedStats(root);
  const maxSize = Math.max(1, ...[...(root.children ? root.children.values() : [])].map((n) => n.size));
  const rows = [];
  const addRows = (dir, depth, parentExcluded) => {
    const items = dir.children ? [...dir.children.values()] : [];
    // Folders first, then larger items first within them.
    items.sort((a, b) => Boolean(b.children) - Boolean(a.children) || b.size - a.size || a.name.localeCompare(b.name));
    for (const item of items.slice(0, SCOPE_MAX_ROWS)) {
      const rule = scopeOwnRule(item);
      const excluded = rule ? rule === "ex" : parentExcluded;
      const isFolder = Boolean(item.children);
      const open = isFolder && scopeState.expanded.has(item.path);
      const row = scopeElement("div", `scope-row${excluded ? " excluded" : ""}${isFolder ? " scope-folder" : ""}${open ? " open" : ""}`, "");
      row.dataset.path = item.path;
      row.style.setProperty("--depth", depth);

      const check = document.createElement("input");
      check.type = "checkbox";
      check.checked = !excluded;
      const off = stats.get(item).files;
      // Shown as half-checked when backed up and excluded items are mixed inside.
      check.indeterminate = isFolder && off > 0 && off < item.files;
      check.title = excluded
        ? (parentExcluded && !rule ? t("상위 폴더가 제외되어 있습니다. 체크하면 이 항목만 예외로 백업합니다") : t("체크하면 백업합니다"))
        : t("체크를 해제하면 백업하지 않습니다");
      check.setAttribute("aria-label", t("{name} 백업", { name: item.name }));
      check.addEventListener("click", (e) => e.stopPropagation());
      check.addEventListener("change", () => {
        setScopeIncluded(item, check.checked);
        renderScopeKeepingScroll();
      });

      const chevron = scopeElement("span", "icon chevron", "");
      if (isFolder) chevron.innerHTML = ICONS.chevron;
      const icon = scopeElement("span", `icon ${isFolder ? "folder" : "file"}`, "");
      icon.innerHTML = isFolder ? ICONS.folder : ICONS.file;

      const nameCell = scopeElement("span", "scope-name", "");
      const label = skipI18n(scopeElement("span", "scope-label", item.name));
      label.title = item.path;
      nameCell.append(label, ...annotationBadges(item.path, isFolder));
      if (item.missing > 0) {
        nameCell.append(scopeElement("span", "scope-missing", isFolder ? t("원본 없음 {missing}개", { missing: item.missing.toLocaleString() }) : t("원본 없음")));
      }

      const desc = scopeElement("span", "scope-desc", "");
      // Children of an excluded folder are only dimmed, without repeating the same mark.
      if (rule === "ex") desc.append(scopeElement("span", "suggest-chip suggest-off", tc("백업 제외", "chip")));
      else if (rule === "in") desc.append(scopeElement("span", "suggest-chip suggest-keep", t("예외로 백업")));
      else if (!excluded) {
        const chip = scopeDescription(item);
        if (chip) desc.append(chip);
      }

      row.append(
        check,
        chevron,
        icon,
        nameCell,
        desc,
        scopeElement("span", "scope-count", isFolder ? t("{files}개", { files: item.files.toLocaleString() }) : ""),
        scopeElement("span", "scope-size", formatBytes(item.size)),
        sizeBar(item.size, maxSize)
      );
      if (isFolder) {
        row.classList.add("clickable");
        row.title = open ? t("클릭하면 접습니다") : t("클릭하면 펼칩니다");
        row.addEventListener("click", () => {
          if (open) scopeState.expanded.delete(item.path);
          else scopeState.expanded.add(item.path);
          renderScopeKeepingScroll();
        });
      }
      row.addEventListener("contextmenu", (e) => {
        e.preventDefault();
        e.stopPropagation();
      });
      rows.push(row);
      if (open) addRows(item, depth + 1, excluded);
    }
    if (items.length > SCOPE_MAX_ROWS) {
      const hidden = (items.length - SCOPE_MAX_ROWS).toLocaleString();
      const more = scopeElement("div", "scope-row scope-more muted", t("용량이 작은 항목 {hidden}개는 표시하지 않습니다.", { hidden }));
      more.style.setProperty("--depth", depth);
      rows.push(more);
    }
  };
  addRows(root, 0, false);
  if (rows.length === 0) rows.push(scopeElement("div", "scope-row scope-more muted", t("파일이 없습니다.")));
  $scopeList.replaceChildren(...rows);

  const { files: off, size: offSize } = stats.get(root);
  $scopeTotal.textContent =
    t("백업 {v}개 · {size}", { v: (root.files - off).toLocaleString(), size: formatBytes(root.size - offSize) }) +
    t("   |   제외 {off}개 · {size}", { off: off.toLocaleString(), size: formatBytes(offSize) });
}

/** Keeps the scroll position when expanding or toggling checks. */
function renderScopeKeepingScroll() {
  const top = $scopeList.scrollTop;
  renderScope();
  $scopeList.scrollTop = top;
}

function showScopeStep(review) {
  $scopeSelect.classList.toggle("hidden", review);
  $scopeReview.classList.toggle("hidden", !review);
  $btnScopeBack.classList.toggle("hidden", !review);
  $btnScopeNext.className = review ? "danger" : "primary";
  if (review) $btnScopeNext.textContent = t("최초 확정");
  else $btnScopeNext.textContent = scopeState.awaiting ? t("다음") : t("저장");
  if (!review) {
    scopeState.plan = null;
    $btnScopeNext.disabled = scopeState.busy || scopeState.loading;
  }
}

function setScopeBusy(busy) {
  scopeState.busy = busy;
  $btnScopeNext.disabled = busy;
  $btnScopeBack.disabled = busy;
}

/** With `preExclude`, unchecks that path and shows it with its containing folders expanded. */
async function openScope(preExclude = null) {
  if (typeof preExclude !== "string") preExclude = null;
  if (!state.selectedPath || scopeState.open) return;
  const info = state.projects.find((p) => p.path === state.selectedPath);
  const request = ++scopeState.request;
  Object.assign(scopeState, {
    open: true,
    loading: true,
    path: state.selectedPath,
    awaiting: Boolean(info && info.awaiting_baseline),
    root: buildScopeTree([]),
    expanded: new Set(),
    excluded: new Map(),
  });
  document.getElementById("scope-title").textContent =
    `${info ? info.name : ""} — ${scopeState.awaiting ? t("정리하고 최초 확정") : t("백업 제외")}`;
  $scopeNotice.textContent = t("파일 목록을 확인하는 중…");
  $scopeList.replaceChildren();
  $scopeTotal.textContent = "";
  showScopeStep(false);
  $scopeModal.classList.remove("hidden");
  $scopeModal.setAttribute("aria-hidden", "false");
  try {
    const scope = await invoke("get_backup_scope", { projectPath: scopeState.path });
    if (request !== scopeState.request) return;
    scopeState.loading = false;
    scopeState.awaiting = scope.awaiting_baseline;
    scopeState.root = buildScopeTree(scope.files);
    scopeState.excluded = new Map(scope.excluded.map((path) => [path.toLowerCase(), path]));
    $scopeNotice.textContent = scopeState.awaiting
      ? t("백업하지 않을 폴더와 파일의 체크를 해제하세요. 원본 파일은 지우지 않으며, 롤백할 때도 건드리지 않습니다.")
      : t("체크를 해제하면 다음 스냅샷부터 저장하지 않고, 롤백할 때도 건드리지 않습니다. 원본 파일과 이미 저장된 백업 데이터는 지우지 않습니다.");
    if (preExclude) {
      let node = scopeState.root;
      for (const part of preExclude.split("/")) {
        const next = node && node.children ? node.children.get(part) : null;
        if (!next) { node = null; break; }
        node = next;
      }
      if (node) {
        setScopeIncluded(node, false);
        // Expand all containing folders so it is visible right away.
        for (let n = node.parent; n && n.path; n = n.parent) scopeState.expanded.add(n.path);
        $scopeNotice.textContent = t("{preExclude} 의 체크를 해제해 두었습니다. 확인한 뒤 진행하세요.\n", { preExclude }) + $scopeNotice.textContent;
      }
    }
    showScopeStep(false);
    renderScope();
    if (preExclude) {
      const target = [...$scopeList.children].find((row) => row.dataset.path === preExclude);
      if (target) target.scrollIntoView({ block: "center" });
    }
  } catch (e) {
    if (request !== scopeState.request) return;
    $scopeNotice.textContent = t("파일 목록을 불러오지 못했습니다.\n{e}", { e });
  }
}

function closeScope() {
  if (!scopeState.open || scopeState.busy) return;
  scopeState.open = false;
  scopeState.request += 1;
  scopeState.root = null;
  scopeState.expanded = new Set();
  scopeState.plan = null;
  $scopeModal.classList.add("hidden");
  $scopeModal.setAttribute("aria-hidden", "true");
}

function renderScopeReview(plan) {
  const parts = [];
  const line = (text, className = "") => parts.push(scopeElement("div", className, text));
  const pathList = (paths) => {
    const more = paths.length > 200 ? t("\n외 {v}개", { v: (paths.length - 200).toLocaleString() }) : "";
    parts.push(scopeElement("div", "scope-paths", paths.slice(0, 200).join("\n") + more));
  };

  const exceptions = plan.excluded.filter((p) => p.startsWith(INCLUDE_PREFIX)).map((p) => p.slice(1));
  const rules = plan.excluded.filter((p) => !p.startsWith(INCLUDE_PREFIX));
  line(t("백업 제외 항목 {n}개", { n: rules.length.toLocaleString() }));
  if (rules.length > 0) pathList(rules);
  if (exceptions.length > 0) {
    line(t("제외한 폴더 안에서 예외로 백업하는 항목 {n}개", { n: exceptions.length.toLocaleString() }));
    pathList(exceptions);
  }
  if (plan.snapshot_id === null) {
    line(
      t("첫 스냅샷만 있는 상태가 아니어서 이미 저장된 백업 데이터는 정리하지 않습니다. 앞으로의 백업에서만 제외합니다."),
      "rollback-notice"
    );
  } else {
    const generated = plan.generated_files || 0;
    const chosen = plan.removed_files - generated;
    line(t("스냅샷 #{snapshot_id}에 남는 파일: {kept_files}개", { snapshot_id: plan.snapshot_id, kept_files: plan.kept_files.toLocaleString() }));
    line(t("스냅샷 #{snapshot_id}에서 빼는 파일: {removed_files}개", { snapshot_id: plan.snapshot_id, removed_files: plan.removed_files.toLocaleString() }));
    if (generated > 0) {
      line(t("  - 체크를 해제한 항목: {chosen}개", { chosen: chosen.toLocaleString() }));
      line(t("  - 빌드 캐시 폴더: {generated}개", { generated: generated.toLocaleString() }));
      line(
        t("빌드 캐시 폴더(.next 등)는 다시 빌드하면 생기므로 처음부터 백업하지 않는 폴더라 정리 목록에 나오지 않습니다. ") +
          t("첫 스냅샷에 들어가 있던 것만 이번에 함께 뺍니다. 원본 폴더는 그대로 둡니다."),
        "rollback-notice"
      );
      const folders = Object.entries(plan.generated_folders || {}).sort((x, y) => y[1] - x[1]);
      if (folders.length > 0) pathList(folders.map(([path, n]) => t("{path}  ({n}개)", { path, n: n.toLocaleString() })));
    }
    line(t("확보할 용량: {size} (백업 데이터와 latest 복사본)", { size: formatBytes(plan.freed_bytes) }));
    if (plan.removed_files > 0) {
      line(
        t("원본 파일은 지우지 않습니다. 하지만 뺀 파일의 백업본은 영구 삭제되어, 첫 스냅샷 당시의 내용으로 되돌릴 수 없습니다."),
        "rollback-notice"
      );
    }
  }
  let consent = null;
  if (plan.missing_originals.length > 0) {
    const count = plan.missing_originals.length.toLocaleString();
    line(t("원본이 없는 파일 {count}개: 백업본을 지우면 되살릴 수 없습니다.", { count }), "scope-missing");
    pathList(plan.missing_originals);
    const label = document.createElement("label");
    consent = document.createElement("input");
    consent.type = "checkbox";
    consent.id = "scope-consent";
    label.append(consent, t(" 원본이 없는 {count}개의 백업본도 영구 삭제합니다.", { count }));
    parts.push(label);
    consent.addEventListener("change", () => {
      $btnScopeNext.disabled = scopeState.busy || !consent.checked;
    });
  }
  line(t("확정하면 자동 백업이 시작되고, 첫 스냅샷 이후 바뀐 내용이 있으면 바로 저장합니다."));
  $scopeReview.replaceChildren(...parts);
  $btnScopeNext.disabled = consent !== null;
}

async function submitScope() {
  if (!scopeState.open || scopeState.busy || scopeState.loading) return;
  const { path: projectPath, awaiting, plan } = scopeState;
  const excluded = [...scopeState.excluded.values()];
  const consent = document.getElementById("scope-consent");
  const discardMissing = Boolean(plan && consent && consent.checked);
  setScopeBusy(true);
  try {
    if (!awaiting) {
      await invoke("set_excluded", { projectPath, excluded });
      setScopeBusy(false);
      closeScope();
      toast(t("백업 제외 목록 저장됨"));
    } else if (!plan) {
      const next = await invoke("plan_baseline", { projectPath, excluded });
      setScopeBusy(false);
      scopeState.plan = next;
      showScopeStep(true);
      renderScopeReview(next);
      return;
    } else {
      const out = await invoke("confirm_baseline", { projectPath, plan, discardMissing });
      setScopeBusy(false);
      closeScope();
      if (out.warnings.length > 0) {
        alert(t("최초 확정은 완료됐지만 일부 데이터를 정리하지 못했습니다.\n\n{v}", { v: out.warnings.join("\n") }));
      } else {
        toast(t("최초 확정 완료 · {size} 확보 · 자동 백업 시작", { size: formatBytes(out.freed_bytes) }));
      }
    }
  } catch (e) {
    setScopeBusy(false);
    // The state may have changed since review, so select and review again.
    showScopeStep(false);
    alert(awaiting ? t("최초 확정 실패\n\n{e}", { e }) : t("저장 실패\n\n{e}", { e }));
  }
  await refreshProjects();
}

document.getElementById("btn-baseline").addEventListener("click", openScope);
document.getElementById("btn-scope").addEventListener("click", openScope);
document.getElementById("btn-scope-close").addEventListener("click", closeScope);
document.getElementById("btn-scope-cancel").addEventListener("click", closeScope);
$btnScopeBack.addEventListener("click", () => showScopeStep(false));
$btnScopeNext.addEventListener("click", submitScope);

// ---- Snapshot assembly ----

const $assembleModal = document.getElementById("assemble-modal");
const $assembleForm = document.getElementById("assemble-form");
const $assembleSnapshot = document.getElementById("assemble-snapshot");
const $assembleDest = document.getElementById("assemble-dest");
const $assembleResult = document.getElementById("assemble-result");
const $btnAssemblePick = document.getElementById("btn-assemble-pick");
const $btnAssembleOpen = document.getElementById("btn-assemble-open");
const $btnAssembleNext = document.getElementById("btn-assemble-next");

const assembleState = {
  open: false,
  busy: false,
  request: 0,
  source: null, // { project: folder path } or { central: project number }
  plan: null,
  consent: null,
  done: false,
};

function updateAssemble() {
  const { busy, plan, consent, done } = assembleState;
  const ready = $assembleSnapshot.value !== "" && $assembleDest.value !== "";
  $assembleForm.classList.toggle("hidden", done);
  $assembleSnapshot.disabled = busy;
  $btnAssemblePick.disabled = busy;
  if (consent) consent.disabled = busy;
  $btnAssembleNext.classList.toggle("hidden", done);
  $btnAssembleNext.textContent = plan ? t("조립 시작") : t("조각 검사");
  $btnAssembleNext.disabled = busy || !ready || (consent !== null && !consent.checked);
  $btnAssembleOpen.classList.toggle("hidden", !done);
}

function resetAssemblePlan() {
  assembleState.plan = null;
  assembleState.consent = null;
  $assembleResult.replaceChildren();
  updateAssemble();
}

function assemblePathList(paths) {
  const more = paths.length > 200 ? t("\n외 {v}개", { v: (paths.length - 200).toLocaleString() }) : "";
  return scopeElement("div", "scope-paths", paths.slice(0, 200).join("\n") + more);
}

async function openAssemble(source, name, snapshotId = null) {
  if (assembleState.open) return;
  const request = ++assembleState.request;
  Object.assign(assembleState, { open: true, source, done: false });
  document.getElementById("assemble-title").textContent = t("{name} — 회차 조립", { name });
  $assembleSnapshot.replaceChildren(new Option(t("회차를 불러오는 중입니다…"), ""));
  $assembleDest.value = "";
  resetAssemblePlan();
  $assembleModal.classList.remove("hidden");
  $assembleModal.setAttribute("aria-hidden", "false");
  try {
    const snaps = await invoke("list_archive_snapshots", { source });
    if (request !== assembleState.request) return;
    $assembleSnapshot.replaceChildren();
    for (const s of snaps) {
      const text = s.damaged
        ? t("#{id} 손상됨", { id: s.id })
        : tn("#{id} · {timestamp} · 파일 {n}개 · {note}", { id: s.id, timestamp: s.timestamp, n: s.file_count.toLocaleString(), note: noteText(s.note) });
      const option = new Option(text, s.id);
      option.disabled = Boolean(s.damaged);
      $assembleSnapshot.append(option);
    }
    const valid = snaps.filter((s) => !s.damaged);
    const chosen = valid.find((s) => s.id === snapshotId) || valid[0];
    $assembleSnapshot.value = chosen ? String(chosen.id) : "";
    if (!chosen) {
      $assembleResult.replaceChildren(
        scopeElement("div", "scope-missing", t("조립할 수 있는 회차가 없습니다."))
      );
    }
    updateAssemble();
  } catch (e) {
    if (request !== assembleState.request) return;
    $assembleResult.replaceChildren(
      scopeElement("div", "scope-missing", t("회차를 불러오지 못했습니다: {e}", { e }))
    );
  }
}

function closeAssemble() {
  if (!assembleState.open || assembleState.busy) return;
  assembleState.open = false;
  assembleState.request += 1;
  $assembleModal.classList.add("hidden");
  $assembleModal.setAttribute("aria-hidden", "true");
}

async function pickAssembleDest() {
  const request = assembleState.request;
  try {
    const dest = await invoke("pick_central_folder");
    if (!dest || request !== assembleState.request || assembleState.busy) return;
    // The check result does not depend on the target folder, so changing the folder does not recheck.
    $assembleDest.value = dest;
    updateAssemble();
  } catch (e) {
    toast(t("폴더 선택 실패: {e}", { e }), true);
  }
}

function renderAssemblePlan(plan) {
  const parts = [];
  const line = (text, className = "") => parts.push(scopeElement("div", className, text));
  const ready = plan.files - plan.damaged.length;
  line(t("조립할 파일: {ready}개 · {size}", { ready: ready.toLocaleString(), size: formatBytes(plan.bytes) }));
  if (!plan.has_folders) {
    line(t("빈 폴더를 기록하기 전에 만든 회차라 빈 폴더는 만들지 않습니다."), "muted");
  }
  if (plan.damaged.length === 0) {
    line(t("모든 조각이 정상입니다."));
  } else {
    const count = plan.damaged.length.toLocaleString();
    line(t("조각이 손상됐거나 없는 파일 {count}개: 이 회차에서는 되살릴 수 없습니다.", { count }), "scope-missing");
    parts.push(assemblePathList(plan.damaged));
    const label = document.createElement("label");
    const consent = document.createElement("input");
    consent.type = "checkbox";
    consent.id = "assemble-consent";
    consent.addEventListener("change", updateAssemble);
    label.append(consent, t(" 이 {count}개를 빼고 나머지만 조립합니다.", { count }));
    parts.push(label);
    assembleState.consent = consent;
  }
  $assembleResult.replaceChildren(...parts);
}

function renderAssembleOutcome(out) {
  const parts = [];
  const line = (text, className = "") => parts.push(scopeElement("div", className, text));
  const complete = out.failed.length === 0 && out.skipped.length === 0;
  line(complete ? t("조립을 완료했습니다.") : t("일부 파일을 빼고 조립했습니다."), complete ? "" : "scope-missing");
  if (out.resumed) {
    line(t("멈췄던 조립을 이어서 했습니다. 이미 맞게 만들어진 파일 {reused}개는 그대로 썼습니다.", { reused: out.reused.toLocaleString() }));
  }
  line(t("만든 파일: {written}개 · {size}", { written: out.written.toLocaleString(), size: formatBytes(out.bytes) }));
  line($assembleDest.value, "muted");
  if (out.skipped.length > 0) {
    line(t("손상돼서 뺀 파일 {n}개", { n: out.skipped.length.toLocaleString() }), "scope-missing");
    parts.push(assemblePathList(out.skipped));
  }
  if (out.failed.length > 0) {
    line(
      t("만들지 못한 항목 {n}개: 원인을 해결한 뒤 같은 폴더를 선택하면 이어서 조립합니다.", { n: out.failed.length.toLocaleString() }),
      "scope-missing"
    );
    parts.push(assemblePathList(out.failed));
  }
  line(t("이 폴더는 등록되지 않았으므로 자동으로 백업되지 않습니다."), "muted");
  $assembleResult.replaceChildren(...parts);
}

async function submitAssemble() {
  const { open, busy, done, source, plan, consent } = assembleState;
  if (!open || busy || done) return;
  const destPath = $assembleDest.value;
  assembleState.busy = true;
  updateAssemble();
  try {
    if (!plan) {
      const snapshotId = Number($assembleSnapshot.value);
      assembleState.plan = await invoke("plan_assembly", { source, snapshotId });
      renderAssemblePlan(assembleState.plan);
    } else {
      const skipDamaged = Boolean(consent && consent.checked);
      const out = await invoke("assemble_snapshot", { source, plan, destPath, skipDamaged });
      assembleState.done = true;
      renderAssembleOutcome(out);
    }
  } catch (e) {
    alert(plan ? t("조립 실패\n\n{e}", { e }) : t("조각 검사 실패\n\n{e}", { e }));
  } finally {
    assembleState.busy = false;
    updateAssemble();
  }
}

$assembleSnapshot.addEventListener("change", resetAssemblePlan);
$btnAssemblePick.addEventListener("click", pickAssembleDest);
$btnAssembleNext.addEventListener("click", submitAssemble);
$btnAssembleOpen.addEventListener("click", async () => {
  try {
    await invoke("open_folder", { path: $assembleDest.value });
  } catch (e) {
    toast(t("폴더 열기 실패: {e}", { e }), true);
  }
});
document.getElementById("btn-assemble-close").addEventListener("click", closeAssemble);
document.getElementById("btn-assemble-cancel").addEventListener("click", closeAssemble);

// ---- Space management ----

const $storageModal = document.getElementById("storage-modal");
const $storageSelect = document.getElementById("storage-select");
const $storageReview = document.getElementById("storage-review");
const $storageUsage = document.getElementById("storage-usage");
const $storageNotice = document.getElementById("storage-notice");
const $storageList = document.getElementById("storage-list");
const $btnStorageMirror = document.getElementById("btn-storage-mirror");
const $btnStorageBack = document.getElementById("btn-storage-back");
const $btnStorageNext = document.getElementById("btn-storage-next");

const storageState = {
  open: false,
  busy: false,
  loaded: false,
  request: 0,
  path: null,
  awaiting: false,
  usage: null,
  snaps: [],
  selected: new Set(),
  plan: null,
  consent: null,
  rebase: null, // snapshot number to use as the new starting point
};

/** The latest intact snapshot and damaged snapshots after it cannot be deleted. */
function isSnapshotDeletable(s) {
  const latest = storageState.snaps.find((other) => !other.damaged);
  return !storageState.awaiting && Boolean(latest) && s.id < latest.id;
}

function updateStorage() {
  const { busy, loaded, plan, consent, usage, selected, awaiting } = storageState;
  $storageSelect.classList.toggle("hidden", plan !== null);
  $storageReview.classList.toggle("hidden", plan === null);
  $btnStorageBack.classList.toggle("hidden", plan === null);
  $btnStorageBack.disabled = busy;
  $btnStorageNext.className = plan ? "danger" : "primary";
  if (plan) {
    $btnStorageNext.textContent = plan.ids.length > 0 ? tn("{n}개 회차 영구 삭제", { n: plan.ids.length }) : t("정리");
    $btnStorageNext.disabled = busy || (consent !== null && !consent.checked);
  } else {
    $btnStorageNext.textContent = selected.size > 0 ? t("선택한 {size}개 삭제 확인", { size: selected.size }) : t("쓰지 않는 데이터 확인");
    $btnStorageNext.disabled = busy || !loaded || awaiting;
  }
  if (consent) consent.disabled = busy;

  $btnStorageMirror.disabled = busy || usage === null;
  if (usage === null) $btnStorageMirror.textContent = t("확인 중");
  else if (usage.mirror_enabled) $btnStorageMirror.textContent = tc("끄기", "action");
  else $btnStorageMirror.textContent = usage.mirror > 0 ? t("남은 복사본 지우기") : t("켜기");
  for (const check of $storageList.querySelectorAll("input")) {
    check.disabled = busy || check.dataset.deletable !== "1";
  }
}

function renderStorage() {
  const { usage, snaps, selected, awaiting } = storageState;
  const total = usage.objects + usage.snapshots + usage.mirror;
  const item = (label, bytes) => {
    const box = scopeElement("div", "", "");
    box.append(scopeElement("div", "muted", label), scopeElement("strong", "", formatBytes(bytes)));
    return box;
  };
  $storageUsage.replaceChildren(
    item(t("전체"), total),
    item(t("파일 내용"), usage.objects),
    item(t("회차 목록"), usage.snapshots),
    item(t("latest 복사본"), usage.mirror)
  );
  $storageNotice.textContent = awaiting
    ? t("최초 확정 전에는 회차를 삭제할 수 없습니다. 정리하고 최초 확정에서 필요 없는 파일을 빼세요.")
    : t("삭제할 회차를 선택하세요. 남은 회차가 함께 쓰는 데이터는 지우지 않고, 삭제한 번호는 다시 쓰지 않습니다. 최신 회차는 삭제할 수 없습니다.");

  const rows = snaps.map((s) => {
    const deletable = isSnapshotDeletable(s);
    const row = scopeElement("label", "rb-row", "");
    const check = document.createElement("input");
    check.type = "checkbox";
    check.value = s.id;
    check.checked = selected.has(s.id);
    check.dataset.deletable = deletable ? "1" : "";
    check.addEventListener("change", () => {
      if (check.checked) selected.add(s.id);
      else selected.delete(s.id);
      updateStorage();
    });
    const text = s.damaged ? t("손상된 회차") : `${s.timestamp} · ${noteText(s.note)}`;
    row.append(check, scopeElement("strong", "", `#${s.id}`), skipI18n(scopeElement("span", "scope-name", text)));
    if (s.is_base) row.append(scopeElement("span", "rb-protected-tag", t("기준")));
    if (!deletable && !awaiting) row.append(scopeElement("span", "muted", t("삭제 불가")));
    return row;
  });
  if (rows.length === 0) rows.push(scopeElement("div", "rb-row scope-row muted", t("회차가 없습니다.")));
  $storageList.replaceChildren(...rows);
}

/** Reloads size and snapshots. `preselect` is selected only if it can be deleted. */
async function loadStorage(preselect = null) {
  const request = ++storageState.request;
  const projectPath = storageState.path;
  Object.assign(storageState, {
    loaded: false, usage: null, snaps: [], selected: new Set(), plan: null, consent: null,
  });
  $storageUsage.replaceChildren();
  $storageList.replaceChildren();
  $storageNotice.textContent = t("용량과 회차를 확인하는 중…");
  updateStorage();
  try {
    const [usage, snaps] = await Promise.all([
      invoke("get_storage_usage", { projectPath }),
      invoke("list_snapshots", { projectPath }),
    ]);
    if (request !== storageState.request) return;
    Object.assign(storageState, { loaded: true, usage, snaps });
    // When used as the starting point, all earlier snapshots are selected.
    if (storageState.rebase) preselect = snaps.filter((s) => s.id < storageState.rebase).map((s) => s.id);
    for (const id of [].concat(preselect ?? [])) {
      const target = snaps.find((s) => s.id === id);
      if (target && isSnapshotDeletable(target)) storageState.selected.add(id);
    }
    renderStorage();
  } catch (e) {
    if (request !== storageState.request) return;
    $storageNotice.textContent = t("용량과 회차를 불러오지 못했습니다.\n{e}", { e });
  }
  updateStorage();
}

async function openStorage(preselect = null, rebase = null) {
  if (!state.selectedPath || storageState.open) return;
  if (blockedByPendingRestore()) return;
  const info = state.projects.find((p) => p.path === state.selectedPath);
  Object.assign(storageState, {
    open: true,
    path: state.selectedPath,
    awaiting: Boolean(info && info.awaiting_baseline),
    rebase,
  });
  document.getElementById("storage-title").textContent =
    `${info ? info.name : ""} — ${rebase ? t("#{rebase}을 새 기준점으로", { rebase }) : t("용량 관리")}`;
  $storageModal.classList.remove("hidden");
  $storageModal.setAttribute("aria-hidden", "false");
  await loadStorage(preselect);
  // When used as the starting point there is nothing to choose, so show the review screen directly.
  if (!rebase || !storageState.loaded) return;
  if (storageState.selected.size > 0) {
    await submitStorage();
  } else {
    storageState.rebase = null;
    closeStorage();
    toast(t("#{rebase} 이전에 지울 수 있는 회차가 없어 이미 기준점입니다", { rebase }));
  }
}

/** Deletes all snapshots before `snap` so history starts fresh from it. */
async function openRebase(snap) {
  await openStorage(null, snap.id);
}

/** Saves the descriptions and notes of the snapshots to delete as a JSON file. */
async function exportSnapshotNotes(ids) {
  try {
    const saved = await invoke("export_snapshot_notes", { projectPath: storageState.path, ids });
    if (saved) {
      toast(t("회차 메모 저장됨 · {saved}", { saved }));
    }
  } catch (e) {
    alert(t("회차 메모를 저장하지 못했습니다\n\n{e}", { e }));
  }
}

function closeStorage() {
  if (!storageState.open || storageState.busy) return;
  storageState.open = false;
  storageState.rebase = null;
  storageState.request += 1;
  $storageModal.classList.add("hidden");
  $storageModal.setAttribute("aria-hidden", "true");
}

function renderDeletePlan(plan) {
  const parts = [];
  const line = (text, className = "") => parts.push(scopeElement("div", className, text));
  const pathList = (paths) => {
    const more = paths.length > 200 ? t("\n외 {v}개", { v: (paths.length - 200).toLocaleString() }) : "";
    parts.push(scopeElement("div", "scope-paths", paths.slice(0, 200).join("\n") + more));
  };
  if (storageState.rebase) {
    line(t("#{rebase}을 새 기준점으로 삼고, 그 이전 회차 {n}개를 삭제합니다.", { rebase: storageState.rebase, n: plan.ids.length }));
    line(t("기준점 회차와 그 뒤의 회차는 그대로 남고, 번호도 바뀌지 않습니다."), "muted");
  }
  const memoIds = annot.path === storageState.path ? plan.ids.filter((id) => annot.snapshots[id]) : [];
  if (plan.ids.length > 0) {
    const box = scopeElement("div", "rollback-notice", "");
    box.append(scopeElement("div", "", memoIds.length > 0
      ? t("삭제하는 회차의 메모 {n}개와 회차 설명도 함께 사라집니다. 필요하면 먼저 파일로 저장하세요.", { n: memoIds.length })
      : t("삭제하는 회차의 설명도 함께 사라집니다. 필요하면 먼저 파일로 저장하세요.")));
    const save = actionButton(t("메모 백업 저장 (JSON)"), "ghost-sm", () => exportSnapshotNotes(plan.ids));
    save.style.marginTop = "6px";
    box.append(save);
    parts.push(box);
  }
  if (plan.ids.length > 0) {
    line(t("삭제할 회차: {v}", { v: plan.ids.map((id) => `#${id}`).join(", ") }));
    line(t("삭제한 뒤의 기준 회차: #{base_id}", { base_id: plan.base_id }));
    line(
      t("원본 파일은 지우지 않습니다. 하지만 삭제한 회차로는 다시 되돌릴 수 없습니다."),
      "rollback-notice"
    );
  } else {
    line(t("회차는 삭제하지 않고, 어떤 회차에서도 쓰지 않는 데이터만 지웁니다."));
  }
  line(t("확보할 용량: {size}", { size: formatBytes(plan.freed_bytes) }));
  if (plan.blocked_by.length > 0) {
    const ids = plan.blocked_by.map((id) => `#${id}`).join(", ");
    line(
      t("손상된 회차({ids})가 어떤 데이터를 쓰는지 알 수 없어, 이번에는 파일 내용을 지우지 않습니다. 손상된 회차도 함께 삭제해야 용량을 확보할 수 있습니다.", { ids }),
      "rollback-notice notice-danger"
    );
  }
  if (plan.lost_undo_steps > 0) {
    line(t("삭제하는 회차가 필요한 되돌리기·다시하기 기록 {lost_undo_steps}개도 쓸 수 없게 됩니다.", { lost_undo_steps: plan.lost_undo_steps }));
  }
  if (plan.lost_files.length > 0) {
    line(
      t("남는 회차와 원본에 없는 파일 {n}개: 삭제하면 되살릴 수 없습니다.", { n: plan.lost_files.length.toLocaleString() }),
      "scope-missing"
    );
    pathList(plan.lost_files);
    const markedLost = annot.path === storageState.path ? plan.lost_files.filter((p) => isMarked(p)) : [];
    if (markedLost.length > 0) {
      line(t("이 중 중요 표시된 파일 {n}개도 되살릴 수 없게 됩니다.", { n: markedLost.length.toLocaleString() }), "rollback-notice notice-danger");
      pathList(markedLost);
    }
  }
  if (plan.damaged.length > 0) {
    line(
      t("최신 회차 #{latest_id}에서 데이터가 손상된 파일 {n}개: 이전 회차에 정상인 다른 내용이 있다면 먼저 되살리세요.", { latest_id: plan.latest_id, n: plan.damaged.length.toLocaleString() }),
      "scope-missing"
    );
    pathList(plan.damaged);
  }
  storageState.consent = null;
  if (plan.lost_files.length > 0 || plan.damaged.length > 0) {
    const label = document.createElement("label");
    const consent = document.createElement("input");
    consent.type = "checkbox";
    consent.id = "storage-consent";
    consent.addEventListener("change", updateStorage);
    label.append(consent, t(" 위 파일을 모두 확인했으며, 그래도 진행합니다."));
    parts.push(label);
    storageState.consent = consent;
  }
  $storageReview.replaceChildren(...parts);
}

async function submitStorage() {
  const { open, busy, loaded, awaiting, path: projectPath, plan, consent, selected } = storageState;
  if (!open || busy || !loaded || awaiting) return;
  storageState.busy = true;
  updateStorage();
  try {
    if (!plan) {
      const ids = [...selected].sort((a, b) => a - b);
      const next = await invoke("plan_delete_snapshots", { projectPath, ids });
      storageState.plan = next;
      renderDeletePlan(next);
      return;
    }
    const acceptLoss = Boolean(consent && consent.checked);
    const out = await invoke("delete_snapshots", { projectPath, plan, acceptLoss });
    if (out.warnings.length > 0) {
      alert(t("일부를 지우지 못했습니다. 남은 회차의 데이터는 지우지 않았습니다.\n\n{v}", { v: out.warnings.join("\n") }));
    } else {
      toast(storageState.rebase
        ? t("#{rebase}이 새 기준점입니다 · 이전 회차 {n}개 삭제 · {size} 확보", { rebase: storageState.rebase, n: out.deleted.length, size: formatBytes(out.freed_bytes) })
        : t("회차 {n}개 삭제 · {size} 확보", { n: out.deleted.length, size: formatBytes(out.freed_bytes) }));
      storageState.rebase = null;
    }
  } catch (e) {
    alert(plan ? t("삭제 실패\n\n{e}", { e }) : t("확인 실패\n\n{e}", { e }));
    if (!plan) return;
  } finally {
    storageState.busy = false;
    updateStorage();
  }
  // The snapshot being viewed or chosen as comparison base may have been deleted.
  historyState.found = null;
  // On success, or if rejected because the state changed, reload and review from the start.
  await Promise.all([loadStorage(), refreshProjects()]);
}

async function toggleMirror() {
  const { busy, usage, path: projectPath } = storageState;
  if (busy || usage === null) return;
  const enabled = !usage.mirror_enabled && usage.mirror === 0;
  const message = enabled
    ? t("최신 회차의 파일을 탐색기에서 볼 수 있게 복사합니다. 원본과 비슷한 용량을 더 사용합니다. 계속할까요?")
    : t("latest 폴더를 모두 지웁니다 ({size}). 이 폴더에 직접 넣은 파일도 함께 지워집니다.\n", { size: formatBytes(usage.mirror) }) +
      t("지우기 전에 최신 회차의 백업 데이터를 검사하며, 회차는 지우지 않습니다. 계속할까요?");
  if (!confirm(message)) return;
  storageState.busy = true;
  updateStorage();
  try {
    const freed = await invoke("set_mirror_enabled", { projectPath, enabled });
    toast(enabled ? t("latest 복사본 켜짐") : t("latest 복사본 꺼짐 · {size} 확보", { size: formatBytes(freed) }));
  } catch (e) {
    alert(t("latest 설정 변경 실패\n\n{e}", { e }));
  } finally {
    storageState.busy = false;
  }
  await loadStorage();
}

document.getElementById("btn-storage").addEventListener("click", () => openStorage());
document.getElementById("btn-storage-close").addEventListener("click", closeStorage);
document.getElementById("btn-storage-cancel").addEventListener("click", closeStorage);
$btnStorageMirror.addEventListener("click", toggleMirror);
$btnStorageNext.addEventListener("click", submitStorage);
$btnStorageBack.addEventListener("click", () => {
  if (storageState.busy) return;
  storageState.plan = null;
  storageState.consent = null;
  updateStorage();
});

// ---- Storage folder not found ----

const $storeModal = document.getElementById("store-modal");
const $storeTitle = document.getElementById("store-title");
const $storeBody = document.getElementById("store-body");
const $btnStoreLater = document.getElementById("btn-store-later");
const $btnStoreFresh = document.getElementById("btn-store-fresh");
const $btnStoreRecheck = document.getElementById("btn-store-recheck");
const $btnStorePick = document.getElementById("btn-store-pick");
const $btnStoreNext = document.getElementById("btn-store-next");

const storeState = {
  open: false,
  busy: false,
  request: 0,
  view: "choose", // "choose" | "reconnect" | "fresh"
  missing: null,
  key: "",        // Last checked state. The dialog is shown again only when it changes.
  plan: null,
  freshPath: null,
  consent: null,
};

const isStoreMissing = (m) => Boolean(m) && (m.central_missing || m.projects.length > 0);
const storePath = displayPath;

/** True if the state changed. With `force`, also reopens a dialog that was closed earlier. */
async function checkMissingStore(force = false) {
  if (storeState.busy) return false;
  const request = ++storeState.request;
  let missing;
  try {
    missing = await invoke("get_missing_store");
  } catch (e) {
    if (force) toast(t("보관소 확인 실패: {e}", { e }), true);
    return false;
  }
  // The state is unknown while the storage folder is being moved.
  if (request !== storeState.request || storeState.busy || missing === null) return false;
  const key = isStoreMissing(missing) ? JSON.stringify(missing) : "";
  const changed = key !== storeState.key;
  storeState.key = key;
  storeState.missing = missing;
  if (key === "") {
    if (storeState.open && storeState.view !== "reconnect") closeStore();
    if (force && !changed) toast(t("보관소가 정상으로 연결되어 있습니다"));
  } else if (changed || force) {
    showStore("choose");
  }
  return changed;
}

function closeStore() {
  if (!storeState.open || storeState.busy) return;
  storeState.open = false;
  $storeModal.classList.add("hidden");
  $storeModal.setAttribute("aria-hidden", "true");
}

function showStore(view) {
  Object.assign(storeState, { open: true, view, consent: null });
  if (view !== "reconnect") storeState.plan = null;
  if (view !== "fresh") storeState.freshPath = null;
  renderStore();
  $storeModal.classList.remove("hidden");
  $storeModal.setAttribute("aria-hidden", "false");
}

function showReconnect(plan) {
  storeState.plan = plan;
  showStore("reconnect");
}

function storeConsent(text) {
  const label = document.createElement("label");
  const consent = document.createElement("input");
  consent.type = "checkbox";
  consent.id = "store-consent";
  consent.addEventListener("change", updateStoreButtons);
  label.append(consent, ` ${text}`);
  storeState.consent = consent;
  return label;
}

function renderStore() {
  const { view, missing, plan, freshPath } = storeState;
  const parts = [];
  const line = (text, className = "") => parts.push(scopeElement("div", className, text));
  const pathList = (paths) =>
    parts.push(scopeElement("div", "scope-paths", paths.map(storePath).join("\n")));
  storeState.consent = null;

  if (view === "choose") {
    $storeTitle.textContent = missing.central_missing
      ? t("중앙 보관소를 찾을 수 없습니다")
      : t("보관소에서 프로젝트를 찾을 수 없습니다");
    line(
      t("보관소를 새로 만들거나 바꾸지 않았습니다. 다시 연결할 때까지 아래 프로젝트의 자동 백업은 중지됩니다."),
      "rollback-notice"
    );
    if (missing.central_root) line(t("지정된 위치: {central_root}", { central_root: storePath(missing.central_root) }));
    if (missing.projects.length > 0) {
      line(t("연결이 끊긴 프로젝트 {n}개", { n: missing.projects.length }));
      pathList(missing.projects);
    }
    line(t("보관소를 옮겼거나 드라이브 문자가 바뀌었다면 '보관소 위치 선택'을 누르세요. 기존 이력을 이어서 사용합니다."));
    line(t("외장하드나 NAS가 분리됐다면 다시 연결한 뒤 '다시 확인'을 누르세요."));
  } else if (view === "reconnect") {
    $storeTitle.textContent = t("기존 이력에 연결");
    line(t("선택한 보관소: {root}", { root: storePath(plan.root) }));
    let missingData = 0;
    for (const item of plan.projects) {
      missingData += item.missing_data;
      const box = scopeElement("div", "central-row", "");
      const meta = scopeElement("div", "central-row-meta", "");
      const latest = item.latest
        ? t("회차 {snapshots}개 · 마지막 #{v} ({v2})", { snapshots: item.snapshots, v: item.latest[0], v2: item.latest[1] })
        : t("회차 {snapshots}개 · 정상인 회차 없음", { snapshots: item.snapshots });
      meta.append(
        scopeElement("div", "central-row-name", storePath(item.project)),
        scopeElement("div", "muted", latest)
      );
      if (item.missing_data > 0) {
        const count = item.missing_data.toLocaleString();
        meta.append(scopeElement("div", "scope-missing", t("마지막 회차의 데이터 {count}개가 없습니다.", { count })));
      }
      box.append(meta);
      parts.push(box);
    }
    if (plan.projects.length > 0) {
      line(t("마지막 회차가 예상보다 오래됐다면 예전에 복사해둔 보관소일 수 있으니 연결하지 마세요."), "rollback-notice");
    } else {
      line(t("연결할 프로젝트는 없으며, 앱의 보관소 위치만 바꿉니다."));
    }
    if (plan.unresolved.length > 0) {
      line(t("이 보관소에 이력이 없어 연결하지 않는 프로젝트"), "scope-missing");
      pathList(plan.unresolved);
    }
    line(t("보관소의 데이터는 옮기거나 지우지 않습니다. 연결하면 자동 백업을 다시 시작하고 그동안 바뀐 파일을 확인합니다. 최초 확정 전인 프로젝트는 확정한 뒤부터 저장합니다."));
    if (missingData > 0) {
      line(t("보관소 복사가 덜 끝났을 수 있습니다. 먼저 원래 보관소를 찾아 다시 복사하세요. 원본에 없는 파일은 되살릴 수 없을 수 있습니다."), "rollback-notice notice-danger");
      parts.push(storeConsent(t("데이터 일부가 없는 것을 확인했으며, 그래도 연결합니다.")));
    }
  } else {
    $storeTitle.textContent = t("새로 시작");
    line(
      t("기존 이력에 연결하지 않고 #1부터 다시 시작합니다. 기존 보관소를 나중에 찾아도 이 이력과 합칠 수 없습니다."),
      "rollback-notice notice-danger"
    );
    if (missing.projects.length > 0) {
      line(t("새로 시작할 프로젝트 {n}개", { n: missing.projects.length }));
      pathList(missing.projects);
      line(t("현재 폴더를 새 첫 스냅샷으로 저장합니다. 원본 파일은 바꾸지 않으며, 기존 설정을 읽을 수 없으면 최초 확정 전 상태로 시작합니다."));
    }
    if (missing.central_missing) {
      line(freshPath ? t("새 보관소 폴더: {freshPath}", { freshPath: storePath(freshPath) }) : t("새 보관소로 쓸 폴더를 선택하세요."));
    } else {
      line(t("현재 보관소를 사용합니다: {v}", { v: storePath(missing.central_root || "") }));
    }
    parts.push(storeConsent(t("기존 이력에 연결하지 않고 새로 시작합니다.")));
  }
  $storeBody.replaceChildren(...parts);
  updateStoreButtons();
}

/** Checks whether the storage folder to start fresh has been chosen. */
function isFreshReady() {
  const { missing, freshPath } = storeState;
  return missing.central_missing ? freshPath !== null : Boolean(missing.central_root);
}

function updateStoreButtons() {
  const { view, busy, consent, missing } = storeState;
  const choose = view === "choose";
  const needsFolder = view === "fresh" && missing.central_missing;
  $btnStoreLater.textContent = choose ? t("나중에") : t("이전");
  $btnStoreFresh.classList.toggle("hidden", !choose);
  $btnStoreRecheck.classList.toggle("hidden", !choose);
  $btnStorePick.classList.toggle("hidden", view === "fresh" && !needsFolder);
  $btnStorePick.className = `${choose ? "primary" : "ghost-sm"}${view === "fresh" && !needsFolder ? " hidden" : ""}`;
  $btnStorePick.textContent = {
    choose: t("보관소 위치 선택"),
    reconnect: t("다른 위치 선택"),
    fresh: t("새 보관소 폴더 선택"),
  }[view];
  $btnStoreNext.className = `${view === "fresh" ? "danger" : "primary"}${choose ? " hidden" : ""}`;
  $btnStoreNext.textContent = view === "fresh" ? t("새로 시작") : t("기존 이력에 연결");
  $btnStoreNext.disabled =
    busy || (consent !== null && !consent.checked) || (view === "fresh" && !isFreshReady());
  for (const button of [$btnStoreLater, $btnStoreFresh, $btnStoreRecheck, $btnStorePick]) {
    button.disabled = busy;
  }
  if (consent) consent.disabled = busy;
}

async function pickStore() {
  if (storeState.busy) return;
  const fresh = storeState.view === "fresh";
  storeState.busy = true;
  updateStoreButtons();
  let plan = null;
  try {
    const path = await invoke("pick_central_folder");
    if (path) plan = await invoke("preview_reconnect", { path });
  } catch (e) {
    alert(t("선택한 폴더를 사용할 수 없습니다.\n\n{e}", { e }));
  }
  storeState.busy = false;
  updateStoreButtons();
  if (!plan) return;

  const nothingMissing = plan.projects.length === 0 && plan.unresolved.length === 0;
  if (plan.projects.length > 0) {
    if (fresh) alert(t("선택한 폴더에서 기존 이력을 찾았습니다. 새로 시작하지 않고 이어서 사용할 수 있습니다."));
    showReconnect(plan);
  } else if (fresh) {
    storeState.freshPath = plan.root;
    renderStore();
  } else if (nothingMissing && plan.is_central_root) {
    showReconnect(plan);
  } else {
    alert(
      t("선택한 폴더에서 이 프로젝트들의 이력을 찾지 못했습니다.\n") +
        t("안에 central.json 파일과 projects 폴더가 있는 보관소 폴더를 선택하세요. 아무것도 바꾸지 않았습니다.")
    );
  }
}

async function submitStore() {
  const { open, busy, view, plan, consent, freshPath } = storeState;
  if (!open || busy || view === "choose" || $btnStoreNext.disabled) return;
  if (blockedByStoreBackup()) return;
  const accepted = Boolean(consent && consent.checked);
  storeState.busy = true;
  updateStoreButtons();
  let done = false;
  try {
    if (view === "reconnect") {
      const count = await invoke("reconnect_store", { plan, acceptMissing: accepted });
      toast(count > 0 ? t("기존 이력에 연결됨 ({count}개)", { count }) : t("보관소 위치 변경됨"));
    } else {
      const out = await invoke("start_fresh_store", { path: freshPath });
      if (out.failed.length > 0) {
        alert(t("새로 시작하지 못한 프로젝트가 있습니다.\n\n{v}", { v: out.failed.join("\n") }));
      } else {
        toast(t("새로 시작됨 ({processed}개)", { processed: out.processed }));
      }
    }
    done = true;
  } catch (e) {
    alert(view === "reconnect" ? t("연결 실패\n\n{e}", { e }) : t("새로 시작 실패\n\n{e}", { e }));
  }
  storeState.busy = false;
  if (done) closeStore();
  else updateStoreButtons();
  // If problems remain, show the dialog again with the new state.
  storeState.key = "";
  await refreshProjects();
  if (settingsModalState.open) await refreshSettingsView();
}

async function recheckStore() {
  if (storeState.busy) return;
  if (await checkMissingStore()) await refreshProjects();
  if (storeState.open) toast(t("아직 보관소를 찾을 수 없습니다"), true);
  else toast(t("보관소를 다시 찾았습니다. 자동 백업은 곧 다시 시작됩니다"));
}

$btnStoreLater.addEventListener("click", () => {
  if (storeState.busy) return;
  // If the connect screen was opened directly from settings, there is no choice screen to return to.
  if (storeState.view === "choose" || !isStoreMissing(storeState.missing)) closeStore();
  else showStore("choose");
});
$btnStoreFresh.addEventListener("click", () => showStore("fresh"));
$btnStoreRecheck.addEventListener("click", recheckStore);
$btnStorePick.addEventListener("click", pickStore);
$btnStoreNext.addEventListener("click", submitStore);

// ---- Storage folder backup ----

const $backupDest = document.getElementById("backup-dest");
const $backupMode = document.getElementById("backup-mode");
const $backupKeep = document.getElementById("backup-keep");
const $backupKeepRow = document.getElementById("backup-keep-row");
const $backupDays = document.getElementById("backup-days");
const $backupTimes = document.getElementById("backup-times");
const $backupCatchUp = document.getElementById("backup-catch-up");
const $backupStatus = document.getElementById("backup-status");
const $backupHistory = document.getElementById("backup-history");
const $btnBackupNow = document.getElementById("btn-backup-now");
const $btnBackupCancel = document.getElementById("btn-backup-cancel");
const BACKUP_MODES = { replace: t("기존 사본 교체"), incremental: t("이어서 저장"), dated: t("날짜별 새 폴더") };
const BACKUP_TRIGGERS = { schedule: tc("일정", "trigger"), "catch-up": t("놓친 일정"), manual: t("지금 백업") };
const backupState = { view: null, dirty: false };

$backupDays.replaceChildren(
  ...WEEKDAYS.map((day, i) => {
    const label = document.createElement("label");
    const box = document.createElement("input");
    box.type = "checkbox";
    box.value = i;
    box.addEventListener("change", markBackupDirty);
    label.append(box, ` ${day}`);
    return label;
  })
);

function backupRepeat() {
  const checked = document.querySelector('input[name="backup-repeat"]:checked');
  return checked ? checked.value : "off";
}

function markBackupDirty() {
  backupState.dirty = true;
  updateBackupForm();
}

function updateBackupForm() {
  $backupKeepRow.classList.toggle("hidden", $backupMode.value !== "dated");
  $backupDays.classList.toggle("hidden", backupRepeat() !== "days");
}

function fillBackupForm(settings) {
  $backupDest.value = displayPath(settings.dest || "");
  $backupMode.value = settings.mode;
  $backupKeep.value = settings.keep;
  for (const radio of document.querySelectorAll('input[name="backup-repeat"]')) {
    radio.checked = radio.value === settings.repeat;
  }
  for (const box of $backupDays.querySelectorAll("input")) {
    box.checked = settings.days.includes(Number(box.value));
  }
  $backupTimes.value = settings.times.join(", ");
  $backupCatchUp.checked = settings.catch_up;
  backupState.dirty = false;
  updateBackupForm();
}

function readBackupForm() {
  return {
    dest: $backupDest.value || null,
    mode: $backupMode.value,
    keep: Math.max(0, Number($backupKeep.value) || 0),
    repeat: backupRepeat(),
    days: [...$backupDays.querySelectorAll("input:checked")].map((box) => Number(box.value)),
    times: $backupTimes.value.split(",").map((t) => t.trim()).filter(Boolean),
    catch_up: $backupCatchUp.checked,
  };
}

function renderBackupStatus(view) {
  const lines = [];
  const line = (text, className = "") => lines.push(scopeElement("div", className, text));
  const last = view.history[0];
  const success = view.history.find((r) => r.ok);
  if (view.running) line(t("보관소 백업 중입니다. 진행 상황은 작업 표시에서 볼 수 있습니다."));
  line(t("마지막 성공: {v}", { v: success ? new Date(success.finished).toLocaleString(DATE_LOCALE) : t("없음") }));
  line(t("다음 예정: {v}", { v: view.next_run || t("없음") }));
  if (last && !last.ok && !view.running) {
    line(t("마지막 백업 실패 ({v}): {error}", { v: new Date(last.finished).toLocaleString(DATE_LOCALE), error: last.error }), "scope-missing");
  }
  $backupStatus.replaceChildren(...lines);

  const rows = view.history.slice(0, 10).map((r) => {
    const when = new Date(r.started).toLocaleString(DATE_LOCALE);
    const text = r.ok
      ? t("성공 · 새로 복사 {copied_files}개 {size} / 전체 {total_files}개", { copied_files: r.copied_files.toLocaleString(), size: formatBytes(r.copied_bytes), total_files: r.total_files.toLocaleString() })
      : t("실패 · {v}", { v: (r.error || "").split("\n")[0] });
    const row = scopeElement("div", r.ok ? "" : "scope-missing", `${when} [${BACKUP_TRIGGERS[r.trigger] || r.trigger} · ${BACKUP_MODES[r.mode]}] ${text}`);
    if (!r.ok) row.title = r.error || "";
    return row;
  });
  $backupHistory.replaceChildren(...rows);

  $btnBackupNow.textContent = last && !last.ok ? t("재시도") : t("지금 백업");
  $btnBackupNow.disabled = view.running;
  $btnBackupCancel.classList.toggle("hidden", !view.running);
}

/** With `fill`, fills the inputs from saved settings. Inputs being edited are not overwritten. */
async function refreshStoreBackup(fill = false) {
  try {
    const view = await invoke("get_store_backup");
    backupState.view = view;
    if (fill || !backupState.dirty) fillBackupForm(view.settings);
    renderBackupStatus(view);
    return view;
  } catch (e) {
    $backupStatus.replaceChildren(scopeElement("div", "scope-missing", t("보관소 백업 설정을 읽지 못했습니다: {e}", { e })));
    return null;
  }
}

async function saveStoreBackup() {
  try {
    const saved = await invoke("save_store_backup", { settings: readBackupForm() });
    fillBackupForm(saved);
    toast(t("보관소 백업 설정 저장됨"));
    await refreshStoreBackup();
    return true;
  } catch (e) {
    alert(t("보관소 백업 설정을 저장하지 못했습니다.\n\n{e}", { e }));
    return false;
  }
}

document.getElementById("btn-backup-pick").addEventListener("click", async () => {
  const picked = await invoke("pick_central_folder");
  if (!picked) return;
  $backupDest.value = picked;
  markBackupDirty();
});
for (const el of [$backupMode, $backupKeep, $backupTimes, $backupCatchUp]) {
  el.addEventListener("change", markBackupDirty);
}
for (const radio of document.querySelectorAll('input[name="backup-repeat"]')) {
  radio.addEventListener("change", markBackupDirty);
}
document.getElementById("btn-backup-save").addEventListener("click", saveStoreBackup);
$btnBackupNow.addEventListener("click", async () => {
  // If settings were edited, save them first and back up with them.
  if (backupState.dirty && !(await saveStoreBackup())) return;
  try {
    await invoke("run_store_backup_now");
  } catch (e) {
    alert(t("보관소 백업을 시작하지 못했습니다.\n\n{e}", { e }));
  }
  await refreshStoreBackup();
});
$btnBackupCancel.addEventListener("click", async () => {
  await invoke("cancel_store_backup");
  toast(t("복사 중인 파일까지 끝내고 멈춥니다"));
});
document.getElementById("btn-backup-log").addEventListener("click", async () => {
  const path = backupState.view && backupState.view.log_path;
  try {
    await invoke("open_in_explorer", { path });
  } catch (_) {
    toast(t("아직 기록된 로그가 없습니다"), true);
  }
});

listen("store-backup-changed", async (evt) => {
  await refreshStoreBackup();
  const event = evt.payload || {};
  if (event.kind === "finished") {
    if (event.ok) toast(t("보관소 백업 완료"));
    else toast(event.error ? t("보관소 백업 실패 · 설정에서 재시도할 수 있습니다 ({error})", { error: event.error }) : t("보관소 백업 실패 · 설정에서 재시도할 수 있습니다"), true);
  } else if (event.kind === "blocked" && !event.scheduled) {
    // A blocked scheduled backup retries silently. Only a manual run reports it.
    toast(t("보관소 백업을 시작하지 못했습니다: {message}", { message: event.message }), true);
  }
});

async function notifyRecoveredFiles() {
  try {
    const files = await invoke("get_recovered_files");
    if (files.length > 0) {
      alert(
        t("아래 설정 파일이 손상돼 마지막으로 저장한 사본으로 읽었습니다. 최근 변경 일부가 빠졌을 수 있으니 확인하세요.\n\n") +
          files.map((f) => displayPath(f)).join("\n")
      );
    }
  } catch (_) {}
}

const mirrorWarned = new Set();

/** Notifies once when the project is opened if the latest copy could not be updated. */
async function notifyMirrorWarning(path) {
  if (mirrorWarned.has(path)) return;
  try {
    const warning = await invoke("get_mirror_warning", { projectPath: path });
    if (warning && state.selectedPath === path) {
      mirrorWarned.add(path);
      toast(t("탐색기용 latest 복사본을 갱신하지 못했습니다: {warning}", { warning }), true);
    }
  } catch (_) {}
}

/** Notifies when the app is opened if a failure happened while hidden in the tray. */
async function notifyBackupFailure() {
  const view = await refreshStoreBackup(true);
  const last = view && view.history[0];
  if (last && !last.ok && !view.running) {
    toast(t("보관소 백업 실패 ({v}) · 설정에서 재시도할 수 있습니다", { v: new Date(last.finished).toLocaleString(DATE_LOCALE) }), true);
  }
}

// ---- Notes · important marks · suggestion marks · context menu ----

const NOTES_FILE = ".foldersvn-notes.json";

// Notes and important marks of the open project. Paths compare in lowercase (Windows is case-insensitive).
const annot = {
  path: null,
  request: 0,
  notes: new Map(), // path → [notes]
  marks: new Set(), // file "a/b.txt", folder "a/b/"
  guards: new Set(), // restore protection, same format
  snapshots: {}, // snapshot number → note
  author: "",
};

const ANNOT_ICONS = {
  star: '<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 1.9l1.8 3.7 4 .6-2.9 2.8.7 4-3.6-1.9-3.6 1.9.7-4L2.2 6.2l4-.6z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>',
  note: '<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M2.75 2.75h10.5v7.5l-3 3h-7.5z M10.25 13.25v-3h3 M5 6h6 M5 8.5h3.5" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" stroke-linecap="round"/></svg>',
};

const lowerKey = (path, isFolder) => `${String(path).toLowerCase()}${isFolder ? "/" : ""}`;

async function loadAnnotations(force = false) {
  const projectPath = state.selectedPath;
  if (!projectPath) return;
  if (!force && annot.path === projectPath) return;
  const request = ++annot.request;
  if (annot.path !== projectPath) {
    Object.assign(annot, { path: projectPath, notes: new Map(), marks: new Set(), guards: new Set(), snapshots: {} });
  }
  try {
    const [data, guards] = await Promise.all([
      invoke("get_annotations", { projectPath }),
      invoke("list_guards", { projectPath }).catch(() => []),
    ]);
    if (request !== annot.request || annot.path !== projectPath) return;
    annot.notes = new Map();
    for (const note of data.notes) {
      const key = lowerKey(note.path, note.is_folder);
      if (!annot.notes.has(key)) annot.notes.set(key, []);
      annot.notes.get(key).push(note);
    }
    annot.marks = new Set(data.marks.map((m) => lowerKey(m.path, m.is_folder)));
    annot.guards = new Set(guards.map((g) => lowerKey(g.path, String(g.kind).toLowerCase() === "folder")));
    annot.snapshots = data.snapshots;
    annot.author = data.author;
  } catch (e) {
    if (request === annot.request) toast(t("메모를 불러오지 못했습니다: {e}", { e }), true);
    return;
  }
  rerenderAnnotations();
}

function rerenderAnnotations() {
  if (historyState.path !== annot.path) return;
  // While the snapshot list is still loading, the placeholder text stays.
  if ($historySnaps.querySelector(".snap-card")) renderSnapList();
  if (historyState.found && document.getElementById("change-groups")) renderHistoryDetail();
}

/** Nearest ancestor folder in the key set, or null. */
function coveringFolder(set, path) {
  const lower = String(path).toLowerCase();
  let end = lower.lastIndexOf("/");
  while (end > 0) {
    const folder = lower.slice(0, end);
    if (set.has(`${folder}/`)) return folder;
    end = folder.lastIndexOf("/");
  }
  return null;
}

/** Important mark state: "self" if on this item, "folder" if on an ancestor folder. */
function markState(path, isFolder) {
  if (annot.marks.has(lowerKey(path, isFolder))) return "self";
  return coveringFolder(annot.marks, path) !== null ? "folder" : null;
}

function isMarked(path, isFolder = false) {
  return markState(path, isFolder) !== null;
}

/** Paths of important-marked items inside the folder, if any. */
function marksInside(folder) {
  const prefix = `${folder.toLowerCase()}/`;
  return [...annot.marks].filter((key) => key.startsWith(prefix));
}

function notesOf(path, isFolder) {
  return annot.notes.get(lowerKey(path, isFolder)) || [];
}

function guardState(path, isFolder) {
  if (annot.guards.has(lowerKey(path, isFolder))) return "self";
  return coveringFolder(annot.guards, path) !== null ? "folder" : null;
}

// Suggestion marks based only on names. Only certain cases are listed; the user decides.
const SUGGEST_FOLDERS = {
  node_modules: [t("빌드 산출물"), t("npm 으로 다시 받을 수 있음 · 빼도 됨"), "skip"],
  bower_components: [t("외부 패키지"), t("다시 받을 수 있음 · 빼도 됨"), "skip"],
  ".venv": [t("파이썬 가상환경"), t("다시 만들 수 있음 · 빼도 됨"), "skip"],
  venv: [t("파이썬 가상환경"), t("다시 만들 수 있음 · 빼도 됨"), "skip"],
  __pycache__: [t("캐시"), t("자동으로 다시 생김 · 빼도 됨"), "skip"],
  ".pytest_cache": [t("캐시"), t("자동으로 다시 생김 · 빼도 됨"), "skip"],
  ".gradle": [t("빌드 캐시"), t("자동으로 다시 생김 · 빼도 됨"), "skip"],
  ".next": [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  ".nuxt": [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  ".angular": [t("빌드 캐시"), t("자동으로 다시 생김 · 빼도 됨"), "skip"],
  ".vs": [t("편집기 설정"), t("자동으로 다시 생김 · 빼도 됨"), "skip"],
  ".idea": [t("편집기 설정"), t("개인 설정 · 빼도 됨"), "skip"],
  target: [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  build: [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  dist: [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  out: [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  bin: [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  obj: [t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  coverage: [t("테스트 결과"), t("다시 만들 수 있음 · 빼도 됨"), "skip"],
  logs: [t("로그"), t("보통 빼도 됨"), "skip"],
  tmp: [t("임시 폴더"), t("보통 빼도 됨"), "skip"],
  temp: [t("임시 폴더"), t("보통 빼도 됨"), "skip"],
  ".git": [t("git 기록"), t("빼면 git 기록은 백업되지 않음 · 빼지 마세요"), "keep"],
};

const SUGGEST_FILES = [
  [/\.(log)$/i, t("로그"), t("보통 빼도 됨"), "skip"],
  [/\.(tmp|temp|swp)$/i, t("임시 파일"), t("빼도 됨"), "skip"],
  [/^~\$/, t("오피스 임시 파일"), t("빼도 됨"), "skip"],
  [/^(thumbs\.db|desktop\.ini|\.ds_store)$/i, t("시스템 파일"), t("빼도 됨"), "skip"],
  [/\.(pdb|obj|o|class|pyc)$/i, t("빌드 산출물"), t("다시 빌드하면 생김 · 빼도 됨"), "skip"],
  [/\.(msi|iso)$/i, t("설치 파일"), t("다시 받을 수 있으면 빼도 됨"), "skip"],
  [/\.tsbuildinfo$/i, t("빌드 캐시"), t("자동으로 다시 생김 · 빼도 됨"), "skip"],
  [/^(package-lock\.json|pnpm-lock\.yaml|yarn\.lock|cargo\.lock|poetry\.lock)$/i, t("패키지 버전 고정"), t("같은 버전으로 다시 받는 데 필요 · 빼지 마세요"), "keep"],
  [/^\.env(\..+)?$/i, t("설정·비밀 정보"), t("다시 만들기 어려움 · 빼지 마세요"), "keep"],
  [/\.(sql|dump|bak|mdb|accdb|sqlite|db)$/i, t("DB 자료"), t("다시 만들기 어려움 · 빼지 마세요"), "keep"],
  [/\.(pem|key|pfx|p12|jks)$/i, t("인증서·키"), t("다시 받기 어려움 · 빼지 마세요"), "keep"],
];

/** { label, detail, tone, folder } or null. folder is the suggested folder (null for files). */
function suggestionFor(path, isFolder) {
  const parts = String(path).split("/").filter(Boolean);
  const folderCount = isFolder ? parts.length : parts.length - 1;
  for (let i = 0; i < folderCount; i += 1) {
    const rule = SUGGEST_FOLDERS[parts[i].toLowerCase()];
    if (rule) return { label: rule[0], detail: rule[1], tone: rule[2], folder: parts.slice(0, i + 1).join("/") };
  }
  if (!isFolder && parts.length > 0) {
    const name = parts[parts.length - 1];
    if (name === NOTES_FILE) return { label: t("메모"), detail: t("FolderSVN 공유 메모 · 빼지 마세요"), tone: "keep", folder: null };
    for (const [pattern, label, detail, tone] of SUGGEST_FILES) {
      if (pattern.test(name)) return { label, detail, tone, folder: null };
    }
  }
  return null;
}

function suggestionChip(suggestion) {
  const chip = scopeElement("span", `suggest-chip suggest-${suggestion.tone}`, `${suggestion.label} · ${suggestion.tone === "skip" ? t("빼도 됨") : t("빼지 마세요")}`);
  chip.title = suggestion.folder ? `${suggestion.folder}: ${suggestion.detail}` : suggestion.detail;
  return chip;
}

/** Important and note marks attached to a row. */
function annotationBadges(path, isFolder) {
  const badges = [];
  const mark = markState(path, isFolder);
  if (mark) {
    const star = scopeElement("span", `annot-badge annot-star${mark === "folder" ? " inherited" : ""}`, "");
    star.innerHTML = ANNOT_ICONS.star;
    star.title = mark === "self" ? t("중요 표시") : t("상위 폴더에 중요 표시: {v}", { v: coveringFolder(annot.marks, path) });
    badges.push(star);
  }
  const notes = notesOf(path, isFolder);
  if (notes.length > 0) {
    const badge = scopeElement("button", "annot-badge annot-note", "");
    badge.type = "button";
    badge.innerHTML = ANNOT_ICONS.note;
    badge.title = notes.map((n) => `[${n.shared ? t("공유") : t("개인")}] ${n.text}`).join("\n\n");
    badge.addEventListener("click", (e) => {
      e.stopPropagation();
      openNoteModal({ kind: "item", path, isFolder });
    });
    badges.push(badge);
  }
  return badges;
}

// ---- Shared context menu ----

/** items: { label, onClick, disabled, title, danger } or "-" (separator). */
function openMenu(x, y, items) {
  closeCtxMenu();
  const menu = document.createElement("div");
  menu.className = "ctx-menu";
  menu.setAttribute("role", "menu");
  menu.style.left = `${x}px`;
  menu.style.top = `${y}px`;
  let lastWasSeparator = true;
  for (const item of items) {
    if (!item) continue;
    if (item === "-") {
      if (!lastWasSeparator) menu.append(scopeElement("div", "ctx-menu-sep", ""));
      lastWasSeparator = true;
      continue;
    }
    if (item.stages) {
      menu.append(stageChoiceRow(item));
      lastWasSeparator = false;
      continue;
    }
    if (item.swatches) {
      menu.append(colorSwatchRow(item));
      lastWasSeparator = false;
      continue;
    }
    const row = scopeElement("div", `ctx-menu-item${item.disabled ? " disabled" : ""}${item.danger ? " danger" : ""}`, item.label);
    if (item.color) {
      const swatch = document.createElement("span");
      swatch.className = "ctx-swatch";
      swatch.style.background = item.color;
      row.prepend(swatch);
    }
    row.setAttribute("role", "menuitem");
    if (item.title) row.title = item.title;
    if (!item.disabled) {
      row.addEventListener("click", () => {
        closeCtxMenu();
        item.onClick();
      });
    }
    menu.append(row);
    lastWasSeparator = false;
  }
  if (menu.lastChild && menu.lastChild.classList.contains("ctx-menu-sep")) menu.lastChild.remove();
  document.body.appendChild(menu);
  ctxMenuEl = menu;
  const rect = menu.getBoundingClientRect();
  if (rect.right > window.innerWidth) menu.style.left = `${Math.max(0, window.innerWidth - rect.width - 4)}px`;
  if (rect.bottom > window.innerHeight) menu.style.top = `${Math.max(0, window.innerHeight - rect.height - 4)}px`;
  setTimeout(() => {
    document.addEventListener("click", onCtxOutside, true);
    document.addEventListener("contextmenu", onCtxOutside, true);
    window.addEventListener("blur", closeCtxMenu);
    window.addEventListener("resize", closeCtxMenu);
  }, 0);
}

/** A row of colors in the menu. Clicking applies immediately. */
function colorSwatchRow(item) {
  const row = scopeElement("div", "ctx-swatch-row", "");
  row.append(scopeElement("span", "ctx-swatch-label", t("색")));
  for (const [color, label] of item.swatches) {
    const swatch = document.createElement("button");
    swatch.type = "button";
    swatch.className = `ctx-swatch-pick${item.current === color ? " current" : ""}`;
    swatch.style.background = color;
    swatch.title = item.current === color ? t("{label} (지금)", { label }) : label;
    swatch.setAttribute("aria-label", swatch.title);
    swatch.addEventListener("click", () => {
      closeCtxMenu();
      item.onPick(color);
    });
    row.append(swatch);
  }
  return row;
}

// 2026-12-04: Clicking anywhere in a date field opens the calendar. Without max the year field accepts 6 digits and does not advance after 4, so the range is set.
document.addEventListener("click", (e) => {
  const input = e.target && e.target.closest ? e.target.closest('input[type="date"]') : null;
  if (!input || input.disabled || input.readOnly) return;
  if (!input.max) input.max = "9999-12-31";
  if (!input.min) input.min = "1900-01-01";
  try {
    input.showPicker();
  } catch (_) {
    // 2026-12-04: Throws if already open or not treated as a user gesture. Keyboard input still works.
  }
});

// Use only the FolderSVN menu instead of the browser default (view source etc.). Text inputs get a copy/paste menu.
document.addEventListener("contextmenu", (e) => {
  const target = e.target;
  if (target && target.closest && target.closest("input, textarea, [contenteditable='true']")) return;
  e.preventDefault();
});

async function copyText(text, message = t("경로를 복사했습니다")) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const area = document.createElement("textarea");
    area.value = text;
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.append(area);
    area.select();
    document.execCommand("copy");
    area.remove();
  }
  toast(message);
}

function fullPathOf(rel) {
  const root = displayPath(state.selectedPath || "").replace(/[\\/]+$/, "");
  return rel ? `${root}${BS}${rel.replaceAll("/", BS)}` : root;
}

function itemMenu(path, isFolder, extra = []) {
  // Before initial confirmation, items can only be dropped on the cleanup screen.
  const project = state.projects.find((p) => p.path === state.selectedPath);
  const awaiting = Boolean(project && project.awaiting_baseline);
  const mark = markState(path, isFolder);
  const guard = guardState(path, isFolder);
  const notes = notesOf(path, isFolder);
  const suggestion = suggestionFor(path, isFolder);
  const items = [
    ...extra,
    "-",
    { label: t("탐색기에서 보기"), onClick: () => revealProjectItem(path, false) },
    isFolder ? null : { label: t("들어 있는 폴더 열기"), onClick: () => revealProjectItem(path, true) },
    { label: t("경로 복사"), onClick: () => copyText(fullPathOf(path)) },
    "-",
    { label: notes.length > 0 ? t("메모 보기·고치기") : t("메모 쓰기"), onClick: () => openNoteModal({ kind: "item", path, isFolder }) },
    mark === "folder"
      ? { label: t("중요 표시 (상위 폴더에 표시됨)"), disabled: true, title: t("상위 폴더: {v}", { v: coveringFolder(annot.marks, path) }) }
      : { label: mark ? t("중요 표시 해제") : t("중요 표시"), onClick: () => toggleMark(path, isFolder, !mark) },
    guard === "folder"
      ? { label: t("복원 방지 (상위 폴더에 걸림)"), disabled: true }
      : {
          label: guard ? t("복원 방지 해제") : t("복원 방지"),
          title: t("복원 방지한 항목은 롤백해도 바뀌지 않습니다"),
          onClick: () => toggleItemGuard(path, isFolder, !guard),
        },
    "-",
    awaiting
      ? { label: isFolder ? t("정리 화면에서 이 폴더 빼기") : t("정리 화면에서 이 파일 빼기"), title: t("최초 확정 전에는 정리 화면에서 뺍니다"), onClick: () => openScope(path) }
      : { label: isFolder ? t("이 폴더를 앞으로 백업에서 빼기") : t("이 파일을 앞으로 백업에서 빼기"), onClick: () => excludeFromBackup(path, isFolder) },
  ];
  if (suggestion && suggestion.folder && suggestion.folder.toLowerCase() !== String(path).toLowerCase() && suggestion.tone === "skip") {
    items.push(awaiting
      ? { label: t("정리 화면에서 {folder} 폴더 전체 빼기", { folder: suggestion.folder }), onClick: () => openScope(suggestion.folder) }
      : { label: t("{folder} 폴더 전체를 앞으로 백업에서 빼기", { folder: suggestion.folder }), onClick: () => excludeFromBackup(suggestion.folder, true) });
  }
  return items;
}

function openChangeMenu(e, change) {
  e.preventDefault();
  const { found } = historyState;
  if (!found) return;
  const extra = [];
  if (!change.is_folder) {
    extra.push(canCompare(change.path)
      ? { label: t("내용 보기"), onClick: () => openDiff(found.snapshot_id, change.path, found.base_id) }
      : { label: t("내용 보기 (비교 불가 형식)"), disabled: true });
    // 2026-12-10: Documents and images from that snapshot can be opened directly.
    if (canOpenFile(change.path)) {
      if (change.kind !== "deleted") extra.push({ label: t("이 회차 파일 열기 (#{id})", { id: found.snapshot_id }), onClick: () => openSnapshotFile(found.snapshot_id, change.path) });
      if (found.base_id !== null && change.kind !== "created") extra.push({ label: t("변경 전 파일 열기 (#{id})", { id: found.base_id }), onClick: () => openSnapshotFile(found.base_id, change.path) });
    }
    extra.push("-");
    if (found.base_id !== null) {
      extra.push({ label: t("변경 전으로 (#{base_id})", { base_id: found.base_id }), onClick: () => openRollbackModal(found.base_id, change.path) });
    }
    extra.push({ label: t("이 회차로 (#{snapshot_id})", { snapshot_id: found.snapshot_id }), onClick: () => openRollbackModal(found.snapshot_id, change.path) });
  }
  openMenu(e.clientX, e.clientY, itemMenu(change.path, change.is_folder, extra));
}

function openGroupMenu(e, folder) {
  e.preventDefault();
  const expandAll = (collapsed) => {
    const folders = new Set(historyState.found.changes.map((c) => parentOf(c.path)));
    for (const f of folders) historyState.collapsed.set(f, collapsed);
    renderChangeGroups();
  };
  const extra = [
    { label: t("모두 펼치기"), onClick: () => expandAll(false) },
    { label: t("모두 접기"), onClick: () => expandAll(true) },
  ];
  if (!folder) {
    openMenu(e.clientX, e.clientY, [...extra, "-", { label: t("프로젝트 폴더 경로 복사"), onClick: () => copyText(fullPathOf("")) }]);
    return;
  }
  openMenu(e.clientX, e.clientY, itemMenu(folder, true, extra));
}

function openSnapMenu(e, snap) {
  e.preventDefault();
  if (snap.damaged) return;
  const note = annot.snapshots[snap.id];
  openMenu(e.clientX, e.clientY, [
    { label: t("바뀐 파일 보기"), onClick: () => openHistory(snap.id) },
    { label: note ? t("회차 메모 고치기") : t("회차 메모 달기"), onClick: () => openNoteModal({ kind: "snapshot", id: snap.id }) },
    "-",
    { label: t("이 회차로 롤백"), onClick: () => openRollbackModal(snap.id) },
    { label: t("빈 폴더에 조립"), onClick: () => openAssemble({ project: state.selectedPath }, $projName.textContent, snap.id) },
    "-",
    { label: t("이 회차를 새 기준점으로"), title: t("이 회차 이전의 회차를 모두 지워 이 회차부터 새로 시작합니다"), onClick: () => openRebase(snap) },
    { label: t("회차 삭제"), danger: true, onClick: () => openStorage(snap.id) },
  ]);
}

async function toggleMark(path, isFolder, marked) {
  try {
    await invoke("set_mark", { projectPath: state.selectedPath, path, isFolder, marked });
    toast(marked ? t("중요 표시: {path}", { path }) : t("중요 표시 해제: {path}", { path }));
  } catch (e) {
    toast(t("중요 표시 실패: {e}", { e }), true);
  }
  await loadAnnotations(true);
}

async function toggleItemGuard(path, isFolder, on) {
  try {
    if (on) {
      await invoke("add_guard", { projectPath: state.selectedPath, path, kind: isFolder ? "folder" : "file", reason: null });
    } else {
      await invoke("remove_guard", { projectPath: state.selectedPath, path });
    }
    toast(on ? t("복원 방지: {path}", { path }) : t("복원 방지 해제: {path}", { path }));
  } catch (e) {
    toast(t("복원 방지 설정 실패: {e}", { e }), true);
  }
  await loadAnnotations(true);
}

/** Asks once more if important-marked items are affected. True to proceed. */
function confirmMarked(action, paths) {
  if (paths.length === 0) return true;
  const shown = paths.slice(0, 10).map((p) => `  ${p}`).join("\n");
  const more = paths.length > 10 ? t("\n  외 {v}개", { v: paths.length - 10 }) : "";
  return confirm(t("중요 표시된 항목입니다.\n\n{shown}{more}\n\n그래도 {action}?", { shown, more, action }));
}

async function excludeFromBackup(path, isFolder) {
  const marked = isMarked(path, isFolder) ? [path] : [];
  if (isFolder) marked.push(...marksInside(path).map((key) => key.replace(/\/$/, "")));
  if (!confirmMarked(t("앞으로 백업에서 빼시겠습니까"), marked)) return;
  const message =
    (isFolder ? t("{path}\n\n이 폴더를 앞으로 백업에서 뺍니다.\n", { path }) : t("{path}\n\n이 파일을 앞으로 백업에서 뺍니다.\n", { path })) +
    t("이미 저장된 회차와 원본 파일은 그대로 둡니다. 설정의 제외 목록에서 다시 넣을 수 있습니다. 계속할까요?");
  if (!confirm(message)) return;
  try {
    await invoke("add_exclusion", { projectPath: state.selectedPath, path });
    toast(t("앞으로 백업에서 뺍니다: {path}", { path }));
    await refreshProjects();
  } catch (e) {
    alert(t("백업에서 빼지 못했습니다\n\n{e}", { e }));
  }
}

// ---- Note dialog ----

const $noteModal = document.getElementById("note-modal");
const $noteTitle = document.getElementById("note-title");
const $noteTarget = document.getElementById("note-target");
const $noteText = document.getElementById("note-text");
const $noteCount = document.getElementById("note-count");
const $noteScope = document.getElementById("note-scope");
const $noteShared = document.getElementById("note-shared");
const $notePrivate = document.getElementById("note-private");
const $noteScopeHint = document.getElementById("note-scope-hint");
const $noteInfo = document.getElementById("note-info");
const $btnNoteSave = document.getElementById("btn-note-save");
const $btnNoteDelete = document.getElementById("btn-note-delete");
const NOTE_MAX = 2000;
const noteState = { open: false, target: null, busy: false };

function noteInfoText(note) {
  if (!note) return "";
  const when = new Date(note.updated).toLocaleString(DATE_LOCALE);
  const mine = !note.author || note.author === annot.author;
  return `${mine ? "" : t("다른 사람이 쓴 메모 · ")}${note.author || t("작성자 모름")} · ${when}`;
}

function updateNoteScopeHint() {
  $noteScopeHint.textContent = $noteShared.checked
    ? t("공유 메모는 이 폴더 안에 저장됩니다. 폴더를 넘겨받은 사람도 볼 수 있고, 회차에 함께 저장돼 롤백하면 그때 내용으로 돌아갑니다.")
    : t("개인 메모는 이 PC의 보관소에만 저장됩니다. 폴더를 넘겨도 따라가지 않고, 롤백해도 바뀌지 않습니다.");
}

function updateNoteCount() {
  $noteCount.textContent = `${[...$noteText.value].length.toLocaleString()} / ${NOTE_MAX.toLocaleString()}`;
}

function openNoteModal(target) {
  if (!state.selectedPath) return;
  noteState.open = true;
  noteState.target = target;
  noteState.busy = false;
  let existing = null;
  if (target.kind === "day") {
    existing = target.text ? { text: target.text } : null;
    $noteTitle.textContent = t("날짜 메모");
    $noteTarget.textContent = target.date;
    $noteScope.classList.add("hidden");
    $noteScopeHint.textContent = t("날짜 메모는 이 PC의 보관소에만 저장되는 개인 메모입니다. 달력과 모아보기에 표시됩니다.");
  } else if (target.kind === "snapshot") {
    existing = annot.snapshots[target.id] || null;
    $noteTitle.textContent = t("회차 메모");
    $noteTarget.textContent = `#${target.id}`;
    $noteScope.classList.add("hidden");
    $noteScopeHint.textContent = t("회차 메모는 이 PC의 보관소에만 저장됩니다. 회차 내용은 바뀌지 않습니다.");
  } else {
    const notes = notesOf(target.path, target.isFolder);
    existing = notes.find((n) => n.shared) || notes[0] || null;
    $noteTitle.textContent = target.isFolder ? t("폴더 메모") : t("파일 메모");
    skipI18n($noteTarget).textContent = target.path;
    $noteScope.classList.remove("hidden");
    $noteShared.checked = Boolean(existing && existing.shared);
    $notePrivate.checked = !$noteShared.checked;
    updateNoteScopeHint();
    if (notes.length > 1) {
      $noteScopeHint.textContent += t(" 이 항목에는 공유 메모와 개인 메모가 모두 있습니다. 저장하면 고른 쪽 하나만 남습니다.");
    }
  }
  $noteText.value = existing ? existing.text : "";
  $noteInfo.textContent = noteInfoText(existing);
  $btnNoteDelete.classList.toggle("hidden", !existing);
  updateNoteCount();
  $noteModal.classList.remove("hidden");
  $noteModal.setAttribute("aria-hidden", "false");
  setTimeout(() => $noteText.focus(), 30);
}

function closeNoteModal() {
  if (!noteState.open || noteState.busy) return;
  noteState.open = false;
  noteState.target = null;
  $noteModal.classList.add("hidden");
  $noteModal.setAttribute("aria-hidden", "true");
}

async function saveNote(text) {
  const target = noteState.target;
  if (!target || noteState.busy) return;
  if ([...text].length > NOTE_MAX) {
    toast(t("메모는 {NOTE_MAX}자까지 쓸 수 있습니다", { NOTE_MAX: NOTE_MAX.toLocaleString() }), true);
    return;
  }
  noteState.busy = true;
  $btnNoteSave.disabled = true;
  $btnNoteDelete.disabled = true;
  try {
    if (target.kind === "day") {
      await invoke("set_day_note", { projectPath: state.selectedPath, date: target.date, text });
    } else if (target.kind === "snapshot") {
      await invoke("set_snapshot_note", { projectPath: state.selectedPath, snapshotId: target.id, text });
    } else {
      await invoke("set_note", {
        projectPath: state.selectedPath,
        path: target.path,
        isFolder: target.isFolder,
        shared: $noteShared.checked,
        text,
      });
      // If a shared note also remains on the other side, delete it too.
      if (!text.trim()) {
        for (const note of notesOf(target.path, target.isFolder)) {
          if (note.shared !== $noteShared.checked) {
            await invoke("set_note", { projectPath: state.selectedPath, path: target.path, isFolder: target.isFolder, shared: note.shared, text: "" });
          }
        }
      }
    }
    toast(text.trim() ? t("메모를 저장했습니다") : t("메모를 지웠습니다"));
    noteState.busy = false;
    closeNoteModal();
  } catch (e) {
    alert(t("메모를 저장하지 못했습니다\n\n{e}", { e }));
  } finally {
    noteState.busy = false;
    $btnNoteSave.disabled = false;
    $btnNoteDelete.disabled = false;
  }
  if (target.kind === "day") {
    if (state.selectedPath) await loadProjectDetail(state.selectedPath);
    return;
  }
  await loadAnnotations(true);
}

$noteText.addEventListener("input", updateNoteCount);
$noteShared.addEventListener("change", updateNoteScopeHint);
$notePrivate.addEventListener("change", updateNoteScopeHint);
$btnNoteSave.addEventListener("click", () => saveNote($noteText.value));
$btnNoteDelete.addEventListener("click", () => {
  if (confirm(t("이 메모를 지웁니다. 계속할까요?"))) saveNote("");
});
$noteModal.addEventListener("click", (e) => {
  if (e.target && e.target.dataset && e.target.dataset.closeNote === "1") closeNoteModal();
});
$noteText.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && e.ctrlKey) {
    e.preventDefault();
    saveNote($noteText.value);
  }
});

// ---- App lock ----

const $lockScreen = document.getElementById("lock-screen");
const $lockTitle = document.getElementById("lock-title");
const $lockPin = document.getElementById("lock-pin");
const $lockMessage = document.getElementById("lock-message");
const $lockForgot = document.getElementById("lock-forgot");
const lockState = { locked: true, enabled: false, idleMinutes: 0, lastActive: Date.now(), file: "", busy: false };

function forgotText(file) {
  return t("번호를 잊으셨으면 FolderSVN 을 끄고 {file} 파일을 지운 뒤 다시 켜세요. 잠금이 꺼집니다.", { file: displayPath(file) });
}

function showLockScreen(message = "") {
  lockState.locked = true;
  closeCtxMenu();
  if (centralChangeState.open) closeCentralChange();
  $lockScreen.classList.remove("hidden");
  $lockTitle.textContent = t("잠금 번호 4자리를 입력하세요");
  $lockPin.classList.remove("hidden");
  $lockPin.value = "";
  $lockMessage.textContent = message;
  $lockForgot.textContent = lockState.file ? forgotText(lockState.file) : "";
  setTimeout(() => $lockPin.focus(), 30);
}

function hideLockScreen() {
  lockState.locked = false;
  lockState.lastActive = Date.now();
  $lockScreen.classList.add("hidden");
  $lockPin.value = "";
  $lockMessage.textContent = "";
}

async function refreshLockStatus() {
  try {
    const status = await invoke("lock_status");
    lockState.enabled = status.enabled;
    lockState.idleMinutes = status.idle_minutes;
    lockState.file = status.file;
    if (status.locked) showLockScreen(status.wait_seconds > 0 ? t("{wait_seconds}초 뒤에 다시 입력하세요.", { wait_seconds: status.wait_seconds }) : "");
    else hideLockScreen();
    return status;
  } catch (e) {
    // If the lock settings cannot be read, stay locked and report the cause.
    $lockScreen.classList.remove("hidden");
    lockState.locked = true;
    $lockTitle.textContent = t("잠금 설정을 읽지 못했습니다");
    $lockPin.classList.add("hidden");
    $lockMessage.textContent = displayText(String(e));
    $lockForgot.textContent = t("FolderSVN 을 끄고 위 잠금 설정 파일을 지운 뒤 다시 켜면 잠금이 꺼집니다.");
    return null;
  }
}

$lockPin.addEventListener("input", async () => {
  $lockPin.value = $lockPin.value.replace(/\D/g, "").slice(0, 4);
  if ($lockPin.value.length < 4 || lockState.busy) return;
  lockState.busy = true;
  try {
    await invoke("unlock_app", { pin: $lockPin.value });
    hideLockScreen();
  } catch (e) {
    $lockPin.value = "";
    $lockMessage.textContent = String(e);
  } finally {
    lockState.busy = false;
  }
});

// While locked, block key input outside the lock screen.
window.addEventListener("keydown", (e) => {
  if (lockState.locked && e.target !== $lockPin) {
    e.preventDefault();
    e.stopPropagation();
    if (!$lockPin.classList.contains("hidden")) $lockPin.focus();
  }
}, true);

for (const type of ["mousemove", "mousedown", "keydown", "wheel"]) {
  window.addEventListener(type, () => { lockState.lastActive = Date.now(); }, { passive: true, capture: true });
}

setInterval(() => {
  if (lockState.locked || !lockState.enabled || lockState.idleMinutes <= 0) return;
  if (Date.now() - lockState.lastActive >= lockState.idleMinutes * 60000) invoke("lock_app").catch(() => {});
}, 15000);

listen("app-locked", () => refreshLockStatus());

// Lock options on the settings screen
const $lockEnabled = document.getElementById("lock-enabled");
const $lockIdle = document.getElementById("lock-idle");
const $lockCurrent = document.getElementById("lock-current");
const $lockNew = document.getElementById("lock-new");
const $btnLockPin = document.getElementById("btn-lock-pin");
const $btnLockNow = document.getElementById("btn-lock-now");
const $lockSettingsHint = document.getElementById("lock-settings-hint");
let lockHasPin = false;

async function refreshLockSettings() {
  const status = await refreshLockStatus();
  if (!status) return;
  lockHasPin = status.has_pin;
  $lockEnabled.checked = status.enabled;
  $lockEnabled.disabled = !status.has_pin;
  $lockIdle.value = String(status.idle_minutes);
  if (![...$lockIdle.options].some((o) => o.value === $lockIdle.value)) $lockIdle.value = "0";
  $lockIdle.disabled = !status.has_pin;
  $lockCurrent.classList.toggle("hidden", !status.has_pin);
  $lockCurrent.value = "";
  $lockNew.value = "";
  $btnLockPin.textContent = status.has_pin ? t("번호 바꾸기") : t("번호 정하기");
  $btnLockNow.disabled = !status.enabled;
  $lockSettingsHint.textContent = status.has_pin
    ? t("잠금을 켜고 끄거나 번호를 바꿀 때는 지금 번호를 입력하세요. {v}", { v: forgotText(status.file) })
    : t("먼저 숫자 4자리 번호를 정한 뒤 잠금을 켜세요.");
}

async function changeLockOptions() {
  const current = lockHasPin ? $lockCurrent.value : null;
  if (lockHasPin && current.length !== 4) {
    toast(t("지금 잠금 번호 4자리를 입력하세요"), true);
    await refreshLockSettings();
    $lockCurrent.focus();
    return;
  }
  try {
    await invoke("set_lock_options", { current, enabled: $lockEnabled.checked, idleMinutes: Number($lockIdle.value) });
    toast($lockEnabled.checked ? t("앱 잠금을 켰습니다") : t("앱 잠금을 껐습니다"));
  } catch (e) {
    toast(String(e), true);
  }
  await refreshLockSettings();
}

$lockEnabled.addEventListener("change", changeLockOptions);
$lockIdle.addEventListener("change", changeLockOptions);
for (const input of [$lockCurrent, $lockNew]) {
  input.addEventListener("input", () => { input.value = input.value.replace(/\D/g, "").slice(0, 4); });
}
$btnLockPin.addEventListener("click", async () => {
  if ($lockNew.value.length !== 4) {
    toast(t("새 번호는 숫자 4자리로 입력하세요"), true);
    return;
  }
  try {
    await invoke("set_lock_pin", { current: lockHasPin ? $lockCurrent.value : null, pin: $lockNew.value });
    toast(lockHasPin ? t("잠금 번호를 바꿨습니다") : t("잠금 번호를 정했습니다. 잠금을 켜려면 위 칸을 체크하세요"));
  } catch (e) {
    toast(String(e), true);
  }
  await refreshLockSettings();
});
$btnLockNow.addEventListener("click", () => {
  closeSettingsModal();
  invoke("lock_app").catch((e) => toast(String(e), true));
});

// ---- Startup check ----

const $startupModal = document.getElementById("startup-modal");
const $startupMode = document.getElementById("startup-mode");
const startupState = { open: false };

let startupScanDone = false;

// Counted after the startup check finishes, so the same files are not read twice.
listen("startup-scan-finished", (evt) => {
  startupScanDone = true;
  const blocked = evt && evt.payload && evt.payload.blocked;
  if (blocked) toast(t("켤 때 변경 확인을 하지 못했습니다: {blocked}", { blocked }), true);
  if (startupMode !== "skip") allowPendingCounts();
});

let startupMode = "ask";

async function askStartupCheck() {
  let view;
  try {
    view = await invoke("get_startup_check");
  } catch (_) {
    allowPendingCounts();
    return;
  }
  startupMode = view.mode;
  if (!view.asking) {
    // If set to "don't check", nothing is counted at startup. Only projects checked manually are counted.
    if (view.mode === "skip") return;
    if (!view.scanning || startupScanDone) allowPendingCounts();
    return;
  }
  startupState.open = true;
  document.getElementById("startup-summary").textContent =
    t("등록된 프로젝트 {total}개 중 켤 때 자동 확인하는 프로젝트가 {auto_count}개입니다. ", { total: view.total, auto_count: view.auto_count }) +
    t("앱이 꺼져 있던 동안 바뀐 파일을 어떻게 확인할까요?");
  document.getElementById("btn-startup-auto").textContent = t("자동 확인 프로젝트만 ({auto_count}개)", { auto_count: view.auto_count });
  document.getElementById("btn-startup-all").textContent = t("모든 프로젝트 ({total}개)", { total: view.total });
  document.getElementById("startup-remember").checked = false;
  $startupModal.classList.remove("hidden");
  $startupModal.setAttribute("aria-hidden", "false");
}

async function chooseStartupCheck(mode) {
  const remember = document.getElementById("startup-remember").checked;
  try {
    await invoke("run_startup_check", { mode, remember });
    toast(mode === "skip" ? t("이번에는 확인하지 않습니다. 실시간 감시는 계속합니다") : t("백그라운드에서 확인합니다"));
    // Counting starts after the notification that the startup check finished.
    startupMode = mode;
  } catch (e) {
    toast(t("확인 시작 실패: {e}", { e }), true);
    return;
  }
  startupState.open = false;
  $startupModal.classList.add("hidden");
  $startupModal.setAttribute("aria-hidden", "true");
}

document.getElementById("btn-startup-auto").addEventListener("click", () => chooseStartupCheck("auto"));
document.getElementById("btn-startup-all").addEventListener("click", () => chooseStartupCheck("all"));
document.getElementById("btn-startup-skip").addEventListener("click", () => chooseStartupCheck("skip"));

async function refreshStartupSetting() {
  try {
    const view = await invoke("get_startup_check");
    $startupMode.value = view.mode;
  } catch (_) {
    $startupMode.value = "ask";
  }
}

$startupMode.addEventListener("change", async () => {
  try {
    await invoke("set_startup_mode", { mode: $startupMode.value });
    toast(t("다음에 켤 때부터 적용합니다"));
  } catch (e) {
    toast(t("설정 실패: {e}", { e }), true);
    await refreshStartupSetting();
  }
});

// ---- Project colors ----

const projectColors = new Map();
const DEFAULT_PROJECT_COLOR = "#8a97a8";
const COLOR_CHOICES = [
  ["#2f6fd0", t("파랑")], ["#7c4dcc", t("보라")], ["#138a8a", t("청록")], ["#d97a14", t("주황")], ["#c2418c", t("분홍")],
  ["#34495e", t("남색")], ["#2a9bd8", t("하늘")], ["#9a6b2f", t("갈색")], ["#4b5bd6", t("남보라")], ["#6b8e23", t("올리브")],
  ["#2f9e5b", t("초록")], ["#d14343", t("빨강")],
];

/** Changes the color; true if it differs from before. */
function setProjectColors(colors) {
  const before = JSON.stringify([...projectColors]);
  projectColors.clear();
  for (const [path, color] of Object.entries(colors)) projectColors.set(path, color);
  return JSON.stringify([...projectColors]) !== before;
}

function colorOf(path) {
  return projectColors.get(path) || DEFAULT_PROJECT_COLOR;
}

function projectDot(path) {
  const dot = document.createElement("span");
  dot.className = "proj-dot";
  dot.style.background = colorOf(path);
  return dot;
}

/** Home calendar cell: a color dot and snapshot count for each project that saved snapshots that day. */
function projectDayDots(projects) {
  const MAX = 4;
  const sorted = [...projects].sort((a, b) => b.snapshot_count - a.snapshot_count);
  const box = document.createElement("div");
  box.className = "cal-proj-dots";
  for (const p of sorted.slice(0, MAX)) {
    const item = document.createElement("span");
    item.className = "cal-proj-dot";
    item.append(projectDot(p.path), document.createTextNode(String(p.snapshot_count)));
    box.append(item);
  }
  if (sorted.length > MAX) box.append(scopeElement("span", "cal-proj-more", `+${sorted.length - MAX}`));
  box.title = sorted.map((p) => t("{name} {snapshot_count}회", { name: p.name, snapshot_count: p.snapshot_count })).join(" · ");
  return box;
}

/** Picks with the Windows color dialog. */
function pickProjectColor(project) {
  const input = document.createElement("input");
  input.type = "color";
  input.value = colorOf(project.path).toLowerCase();
  input.className = "color-picker-input";
  input.addEventListener("change", () => {
    input.remove();
    if (/^#[0-9a-f]{6}$/i.test(input.value)) changeProjectColor(project, input.value.toLowerCase());
  });
  // Closing without picking sends no change, so clean up when the window is activated again.
  window.addEventListener("focus", () => setTimeout(() => input.remove(), 1000), { once: true });
  document.body.append(input);
  input.click();
}

async function changeProjectColor(project, color) {
  try {
    await invoke("set_project_color", { projectPath: project.path, color });
    projectColors.set(project.path, color);
    renderProjectList();
    // Redraw the home calendar, project calendar and day details with the same colors.
    await loadCalendar();
    if (calState.selectedDate) renderDayDetail(calState.selectedDate);
    if (state.view === "project" && state.selectedPath === project.path) await selectProject(project.path);
  } catch (e) {
    toast(t("색을 바꾸지 못했습니다: {e}", { e }), true);
  }
}

// ---- UI language ----

const $settingsLanguage = document.getElementById("settings-language");
$settingsLanguage.value = I18N.lang;
$settingsLanguage.addEventListener("change", async () => {
  const code = $settingsLanguage.value;
  try {
    await invoke("set_language", { language: code });
    I18N.setLang(code);
    location.reload();
  } catch (e) {
    $settingsLanguage.value = I18N.lang;
    toast(t("언어를 바꾸지 못했습니다: {e}", { e }), true);
  }
});

// 2026-12-08: If the language saved in the program differs from the UI, switch to it and reload.
async function syncLanguage() {
  try {
    const code = await invoke("get_language");
    if (code !== I18N.lang) {
      I18N.setLang(code);
      location.reload();
      return false;
    }
  } catch (_) {
    // 2026-12-08: If it cannot be checked, continue with the current language.
  }
  return true;
}

// ---- Initial boot ----

(async () => {
  if (!(await syncLanguage())) return;
  refreshLockStatus();
  showHome();
  await initCalendar();
  await refreshProjects();
  await notifyRecoveredFiles();
  await askStartupCheck();
  await refreshBackupFailures();
  await notifyBackupFailure();
})();

// ---- 2026-12-10: Continue the old history when re-registering ----

const $historyModal = document.getElementById("history-modal");
const prevHistoryState = { open: false, resolve: null };

/** Returns the id of the history to continue, null to start fresh, or undefined if cancelled. */
function askPreviousHistory(found) {
  document.getElementById("history-summary").textContent = found.length === 1
    ? t("이 폴더는 전에 등록했던 백업 이력이 보관소에 남아 있습니다. 이어갈까요?")
    : t("이 폴더의 백업 이력이 보관소에 {n}개 남아 있습니다. 이어갈 이력을 고르거나 새로 시작하세요.", { n: found.length });
  const $list = document.getElementById("history-list");
  $list.replaceChildren();
  found.forEach((h, i) => {
    const label = document.createElement("label");
    label.className = "history-item";
    const radio = document.createElement("input");
    radio.type = "radio";
    radio.name = "history-pick";
    radio.value = h.id;
    radio.checked = i === 0;
    const text = document.createElement("span");
    const name = document.createElement("strong");
    name.textContent = h.name;
    name.setAttribute("data-i18n-skip", "");
    const meta = document.createElement("span");
    meta.className = "history-meta";
    meta.textContent = t("회차 {n}개 · 마지막 {last} · 처음 등록 {created}", { n: h.snapshots, last: h.last_time || t("없음"), created: h.created_at });
    text.append(name, meta);
    label.append(radio, text);
    $list.append(label);
  });
  prevHistoryState.open = true;
  $historyModal.classList.remove("hidden");
  $historyModal.setAttribute("aria-hidden", "false");
  return new Promise((resolve) => { prevHistoryState.resolve = resolve; });
}

function closePreviousHistory(result) {
  if (!prevHistoryState.open) return;
  prevHistoryState.open = false;
  $historyModal.classList.add("hidden");
  $historyModal.setAttribute("aria-hidden", "true");
  const resolve = prevHistoryState.resolve;
  prevHistoryState.resolve = null;
  if (resolve) resolve(result);
}

document.getElementById("btn-history-cancel").addEventListener("click", () => closePreviousHistory(undefined));
document.getElementById("btn-history-fresh").addEventListener("click", () => closePreviousHistory(null));
document.getElementById("btn-history-continue").addEventListener("click", () => {
  const picked = document.querySelector('#history-list input[name="history-pick"]:checked');
  closePreviousHistory(picked ? picked.value : undefined);
});
