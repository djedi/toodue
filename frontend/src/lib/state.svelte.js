import { api, request, setUnauthorizedHandler, isOfflineError } from './api.js';
import { todayStr } from './dates.js';
import { apiUrl, isNative, isTauri, sessionToken, setSessionToken } from './native.js';
import {
  clearOfflineState,
  createOfflineProject,
  createOfflineTask,
  hasQueuedOperations,
  loadSnapshot,
  queueProjectCreate,
  queueProjectDelete,
  queueProjectReorder,
  offlineServerId,
  queueProjectPatch,
  queueTaskCreate,
  queueTaskDelete,
  queueTaskPatch,
  replayQueuedOperations,
  saveSnapshot
} from './offlineStore.js';

export const data = $state({
  user: undefined, // undefined = booting, null = signed out
  projects: [],
  tasks: [],
  templates: [],
  ready: false,
  offline: typeof navigator !== 'undefined' ? !navigator.onLine : false,
  syncPending: false
});

export const ui = $state({
  view: 'today',
  projectId: null,
  openTaskId: null,
  swipedTaskId: null, // task row whose swipe-to-delete action is revealed (mobile)
  selecting: false, // multi-select mode for task rows
  selectedIds: [], // ids of selected tasks while selecting
  selectedParents: {}, // id -> parent_id for selected tasks (bulk delete skips children of selected parents)
  selectionGen: 0, // bumped whenever selection starts/ends so stale bulk operations don't touch it
  quickAdd: null, // null or { project_id?, due_date?, parent_id? }
  showSettings: false,
  showShortcuts: false, // keyboard shortcuts help dialog
  toast: null,
  theme: 'system',
  colorScheme: 'sky'
});

// Components (e.g. the task modal) listen here for raw server events.
export const bus = new EventTarget();

setUnauthorizedHandler(() => {
  resetMutationState();
  if (!data.offline && data.user) data.user = null;
});

/* ---------- theme ---------- */

function systemPrefersDark() {
  // Prefer an explicit light OS signal when available. Some embedded browsers can report
  // dark aggressively; this keeps System aligned with macOS/iOS light mode when it says so.
  if (matchMedia('(prefers-color-scheme: light)').matches) return false;
  return matchMedia('(prefers-color-scheme: dark)').matches;
}

export function applyTheme() {
  const dark = ui.theme === 'dark' || (ui.theme === 'system' && systemPrefersDark());
  document.documentElement.classList.toggle('dark', dark);
  document.documentElement.dataset.colorScheme = ui.colorScheme || 'sky';
}

export function setTheme(t) {
  ui.theme = t;
  localStorage.setItem('toodue-theme', t);
  applyTheme();
}

export function setColorScheme(s) {
  ui.colorScheme = s;
  localStorage.setItem('toodue-color-scheme', s);
  applyTheme();
}

/* ---------- toast ---------- */

let toastTimer;
export function toast(msg) {
  ui.toast = msg;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (ui.toast = null), 3500);
}

function saveCurrentSnapshot() {
  if (data.user) saveSnapshot({ user: data.user, projects: data.projects, tasks: data.tasks });
}

function restoreSnapshot() {
  const snapshot = loadSnapshot();
  if (!snapshot?.user) return false;
  data.user = snapshot.user;
  data.projects = snapshot.projects ?? [];
  data.tasks = snapshot.tasks ?? [];
  data.ready = true;
  data.offline = true;
  return true;
}

function markOffline() {
  data.offline = true;
}

function markOnline() {
  data.offline = false;
  if (!data.user) return;
  if (hasQueuedOperations()) {
    syncOfflineQueue().catch(() => {});
  } else {
    // An edit that fails while this loads gets queued: send it once the refresh is done.
    const gen = sessionGen;
    refresh()
      .catch(() => {})
      .then(() => {
        // Whether or not the refresh worked, send anything that got queued meanwhile.
        if (gen === sessionGen && data.user && hasQueuedOperations()) return syncOfflineQueue();
      })
      .catch(() => {});
    if (!es) connectSSE();
  }
}

function mutationOffline(err) {
  if (!isOfflineError(err)) return false;
  markOffline();
  return true;
}

function applyLocalTaskPatch(task, fields) {
  const now = new Date().toISOString();
  const updated = { ...task, updated_at: now, _offline: true };
  if ('completed' in fields) updated.completed_at = fields.completed ? now : null;
  for (const key of ['name', 'description', 'due_date', 'due_time', 'deadline', 'repeat_rule', 'priority', 'project_id']) {
    if (key in fields) updated[key] = fields[key];
  }
  if (fields.due_date === null) {
    updated.due_time = null;
    updated.repeat_rule = null;
  }
  return updated;
}

function offlineToast() {
  toast('Saved offline — will sync when you reconnect.');
}

function requireOnlineAction() {
  if (data.offline || (typeof navigator !== 'undefined' && navigator.onLine === false)) {
    markOffline();
    toast('That action needs a connection. Core task/project edits still work offline.');
    return false;
  }
  return true;
}

/* ---------- routing (hash based, PWA friendly) ---------- */

export function navigate(view, projectId = null) {
  location.hash = view === 'project' ? `#/project/${projectId}` : `#/${view}`;
}

export function syncRoute() {
  ui.swipedTaskId = null;
  endSelection();
  const parts = location.hash.replace(/^#\/?/, '').split('/');
  if (parts[0] === 'project' && parts[1]) {
    ui.view = 'project';
    ui.projectId = Number(parts[1]);
  } else if (['inbox', 'today', 'upcoming', 'projects'].includes(parts[0])) {
    ui.view = parts[0];
    ui.projectId = null;
  } else if (parts[0] === 'browse') {
    // Old name for the Projects tab; keep bookmarks working.
    ui.view = 'projects';
    ui.projectId = null;
  } else {
    ui.view = 'today';
    ui.projectId = null;
  }
}

/* ---------- multi-select ---------- */

export function startSelection(task = null) {
  if (data.syncPending) return; // ids are being swapped for real ones; selecting now would go stale
  ui.swipedTaskId = null;
  if (!ui.selecting) ui.selectionGen++;
  ui.selecting = true;
  if (task && !ui.selectedIds.includes(task.id)) {
    ui.selectedIds = [...ui.selectedIds, task.id];
    ui.selectedParents[task.id] = task.parent_id ?? null;
  }
}

export function toggleSelected(task) {
  if (data.syncPending) return;
  if (ui.selectedIds.includes(task.id)) {
    ui.selectedIds = ui.selectedIds.filter((x) => x !== task.id);
    delete ui.selectedParents[task.id];
  } else {
    ui.selectedIds = [...ui.selectedIds, task.id];
    ui.selectedParents[task.id] = task.parent_id ?? null;
  }
}

export function endSelection() {
  if (ui.selecting) ui.selectionGen++;
  ui.selecting = false;
  ui.selectedIds = [];
  ui.selectedParents = {};
}

// Drop ids that no longer exist (deleted here or elsewhere) from the selection.
function unselect(ids) {
  if (!ui.selectedIds.length) return;
  const gone = new Set(ids);
  ui.selectedIds = ui.selectedIds.filter((x) => !gone.has(x));
  for (const id of gone) delete ui.selectedParents[id];
}

/* ---------- data loading ---------- */

export async function boot() {
  ui.theme = localStorage.getItem('toodue-theme') || 'system';
  ui.colorScheme = localStorage.getItem('toodue-color-scheme') || 'sky';
  applyTheme();
  matchMedia('(prefers-color-scheme: light)').addEventListener('change', applyTheme);
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', applyTheme);
  window.addEventListener('hashchange', syncRoute);
  window.addEventListener('online', markOnline);
  window.addEventListener('offline', markOffline);
  syncRoute();

  try {
    data.user = await api.get('/auth/me');
    data.offline = false;
  } catch (err) {
    if (isOfflineError(err) && restoreSnapshot()) return;
    data.user = null;
    return;
  }
  await afterSignIn();
}

export async function afterSignIn() {
  await refresh();
  connectSSE();
  data.ready = true;
  syncOfflineQueue().catch(() => {});
}

export async function refresh() {
  const gen = sessionGen;
  try {
    const [projects, tasks, templates] = await Promise.all([api.get('/projects'), api.get('/tasks'), api.get('/templates')]);
    // Signed out (and maybe into another account) while this was loading: not ours to apply.
    if (gen !== sessionGen) return;
    data.projects = projects;
    applyServerTasks(tasks);
    data.templates = templates;
    data.offline = false;
    saveCurrentSnapshot();
    bus.dispatchEvent(new CustomEvent('tasks-refreshed'));
  } catch (err) {
    if (gen !== sessionGen) return; // signed out meanwhile: don't restore anyone's snapshot
    if (isOfflineError(err) && restoreSnapshot()) return;
    throw err;
  }
}

// Replace the task list with the server's, keeping optimistic state: rows for creates still in
// flight, pending edits re-applied on top of fresh confirmed state, and local deletions hidden.
function applyServerTasks(tasks) {
  const inflight = data.tasks.filter((t) => pendingCreates.has(t.id));
  data.tasks = [
    ...tasks.filter((t) => !deletedTaskIds.has(t.id) && !deletedTaskIds.has(t.parent_id)),
    ...inflight
  ];
  for (const [id, edit] of taskEdits) {
    const fresh = tasks.find((t) => t.id === id);
    if (fresh) edit.base = fresh;
    projectTask(id);
  }
}

export async function refreshTasks() {
  try {
    applyServerTasks(await api.get('/tasks'));
    data.offline = false;
    saveCurrentSnapshot();
    // Views holding their own lists (completed tasks) re-fetch on this.
    bus.dispatchEvent(new CustomEvent('tasks-refreshed'));
  } catch (err) {
    if (!isOfflineError(err)) throw err;
    markOffline();
  }
}

export async function refreshProjects() {
  try {
    data.projects = await api.get('/projects');
    data.offline = false;
    saveCurrentSnapshot();
  } catch (err) {
    if (!isOfflineError(err)) throw err;
    markOffline();
  }
}

export async function refreshTemplates() {
  if (!requireOnlineAction()) return;
  data.templates = await api.get('/templates');
}

/* ---------- realtime ---------- */

let es;

let sseGen = 0;
let sseRetry;

// `resync`: this replaces a stream that dropped, so events may have been missed meanwhile.
export function connectSSE({ resync = false } = {}) {
  if (data.offline) return;
  if (es) es.close();
  es = null;
  clearTimeout(sseRetry);
  const gen = ++sseGen;
  if (!isNative) {
    openEventStream(apiUrl('/events'), gen, resync);
    return;
  }
  // Native: EventSource can't send the bearer header, so trade it for a one-use, 60-second
  // link token for this one connection (never the session token itself in the URL).
  api
    .post('/auth/link-token', { path: '/events' })
    .then(({ token }) => {
      if (gen === sseGen) openEventStream(`${apiUrl('/events')}?link_token=${encodeURIComponent(token)}`, gen, resync);
    })
    .catch(() => retrySSE(gen));
}

function retrySSE(gen) {
  if (gen !== sseGen) return; // a newer connection attempt owns the retry timer
  clearTimeout(sseRetry);
  sseRetry = setTimeout(() => {
    if (gen !== sseGen || !data.user) return;
    // Still offline (say, a failed request marked it): keep trying until it isn't, since the
    // browser may never fire an "online" event to restart us.
    if (data.offline) retrySSE(gen);
    else connectSSE({ resync: true });
  }, 3000);
}

function openEventStream(url, gen, resync) {
  es = new EventSource(url);
  let opens = 0;
  es.onopen = () => {
    data.offline = false;
    // Reopened after a drop (ours or the browser's own reconnect): catch up on what was missed.
    if (resync || opens++ > 0) refresh().catch(() => {});
  };
  const source = es;
  es.onerror = () => {
    const closed = source.readyState === EventSource.CLOSED;
    // A closed stream never reconnects by itself: forget it, so coming back online (or the
    // retry below) opens a new one.
    if (closed && es === source) es = null;
    if (typeof navigator !== 'undefined' && navigator.onLine === false) markOffline();
    // A link token works once: when the browser's own reconnect is refused, get a new one.
    else if (isNative && closed) retrySSE(gen);
  };
  es.onmessage = (e) => {
    if (!e.data || e.data === 'ping') return;
    let ev;
    try {
      ev = JSON.parse(e.data);
    } catch {
      return;
    }
    handleEvent(ev);
    bus.dispatchEvent(new CustomEvent('server-event', { detail: ev }));
  };
}

export function disconnectSSE() {
  if (es) es.close();
  es = null;
  sseGen++;
  clearTimeout(sseRetry);
}

function upsert(list, item) {
  const i = list.findIndex((x) => x.id === item.id);
  if (i >= 0) list[i] = item;
  else list.push(item);
}

// Tasks deleted outside the local mutation pipeline (another client, a purge): tombstone them
// and their subtasks so no pending edit or late response can bring them back.
export function markTasksDeleted(ids) {
  const gone = new Set(ids);
  if (!gone.size) return;
  const isGone = (t) => gone.has(t.id) || gone.has(t.parent_id);
  const tombstone = (id) => {
    deletedTaskIds.add(id);
    confirmedDeletedIds.add(id);
    taskEdits.delete(id);
  };
  for (const t of data.tasks) if (isGone(t)) tombstone(t.id);
  for (const [cid, e] of taskEdits) if (isGone(e.base)) tombstone(cid);
  for (const id of gone) tombstone(id);
  unselect([
    ...gone,
    ...data.tasks.filter((t) => gone.has(t.parent_id)).map((t) => t.id),
    ...ui.selectedIds.filter((x) => gone.has(ui.selectedParents[x]))
  ]);
  data.tasks = data.tasks.filter((t) => !isGone(t));
  if (gone.has(ui.openTaskId)) ui.openTaskId = null;
  bus.dispatchEvent(new CustomEvent('tasks-removed', { detail: { ids: [...gone] } }));
}

function handleEvent({ type, data: d }) {
  switch (type) {
    case 'task.upsert':
      // The main list only holds incomplete tasks; detail views listen on the bus.
      reconcileTask(d);
      break;
    case 'task.remove':
      markTasksDeleted([d.id]);
      break;
    case 'tasks.remove':
      // A bulk purge elsewhere (or our own, echoed back).
      markTasksDeleted(d.ids ?? []);
      break;
    case 'tasks.refresh':
      refreshTasks().catch(() => {});
      break;
    case 'projects.refresh':
      refreshProjects().catch(() => {});
      break;
    case 'project.upsert': {
      const known = data.projects.some((p) => p.id === d.id);
      upsert(data.projects, d);
      if (!known) refreshTasks().catch(() => {});
      break;
    }
    case 'project.remove':
      dropProjectLocally(d.id);
      break;
  }
  saveCurrentSnapshot();
}

// `cascade` is for a delete made here: the server removes the whole subtree. Server events name
// each removed project on its own, and losing access to a parent leaves its children reachable.
function dropProjectLocally(id, { cascade = false } = {}) {
  const dropped = new Set([id]);
  const owner = data.projects.find((p) => p.id === id)?.owner_id;
  let grew = cascade;
  while (grew) {
    grew = false;
    for (const p of data.projects) {
      if (!dropped.has(p.id) && p.parent_id != null && dropped.has(p.parent_id)) {
        // Like the server: someone else's project nested inside moves to the top level.
        if (p.owner_id !== owner) p.parent_id = null;
        else {
          dropped.add(p.id);
          grew = true;
        }
      }
    }
  }
  data.projects = data.projects.filter((p) => !dropped.has(p.id));
  // Pending edits on the project's tasks must not bring them back.
  for (const t of data.tasks) if (dropped.has(t.project_id)) deletedTaskIds.add(t.id);
  for (const [tid, e] of taskEdits) {
    if (dropped.has(e.base.project_id)) {
      deletedTaskIds.add(tid);
      taskEdits.delete(tid);
    }
  }
  unselect(data.tasks.filter((t) => dropped.has(t.project_id)).map((t) => t.id));
  const goneTasks = new Set(data.tasks.filter((t) => dropped.has(t.project_id)).map((t) => t.id));
  data.tasks = data.tasks.filter((t) => !dropped.has(t.project_id));
  // After a real delete, a subtask elsewhere whose parent went with the project becomes a task
  // of its own, as on the server. (Losing access to a project changes nothing on the server.)
  if (cascade) {
    for (const t of data.tasks) if (goneTasks.has(t.parent_id)) t.parent_id = null;
    // Pending edits project from their base: detach there too, or the next projection would
    // bring the deleted parent back.
    for (const e of taskEdits.values()) {
      if (goneTasks.has(e.base.parent_id)) e.base = { ...e.base, parent_id: null };
    }
  }
  if (ui.view === 'project' && dropped.has(ui.projectId)) navigate('projects');
}

/* ---------- selectors ---------- */

export function inboxProject() {
  return data.projects.find((p) => p.is_inbox);
}

export function projectById(id) {
  return data.projects.find((p) => p.id === id);
}

// Incomplete tasks (subtasks included, like the server's active_count) per project, from the
// live task list so counters follow local adds, deletes, completions and moves immediately.
export function activeCounts() {
  const counts = new Map();
  for (const t of data.tasks) {
    if (!t.completed_at) counts.set(t.project_id, (counts.get(t.project_id) ?? 0) + 1);
  }
  return counts;
}

/* ---------- actions ---------- */

export async function syncOfflineQueue() {
  if (data.syncPending || !hasQueuedOperations()) return;
  if (typeof navigator !== 'undefined' && navigator.onLine === false) {
    markOffline();
    return;
  }
  data.syncPending = true;
  const gen = sessionGen;
  let done;
  syncDone = new Promise((r) => (done = r));
  try {
    if (hasQueuedOperations()) endSelection(); // replay swaps temp ids for real ones; a selection can't follow
    const result = await replayQueuedOperations({ request, refresh });
    if (result.replayed) endSelection();
    data.offline = false;
    connectSSE();
    if (result.replayed) toast('Offline changes synced.');
  } catch (err) {
    if (isOfflineError(err)) markOffline();
    else toast(`Could not sync offline changes: ${err.message}`);
    throw err;
  } finally {
    // Only this session's replay may say syncing is over (another may have started since).
    if (gen === sessionGen) data.syncPending = false;
    done();
  }
}

// Settles when the current offline replay finishes (resolved immediately when none runs).
let syncDone = Promise.resolve();

/*
 * Mutations apply to local state immediately (optimistic), then reconcile with the server
 * response. On a network failure the change is queued for later sync; on any other error the
 * local change is rolled back and the error is rethrown so callers can toast it.
 */

// Temp id -> promise of the real task, for creates still in flight. A patch or delete on a
// just-added task waits for the server id instead of hitting /tasks/<temp id>.
const pendingCreates = new Map();
// Temp id -> real id for creates that have completed (delayed callbacks may still hold the temp id).
const createdIds = new Map();

// Ids deleted optimistically (or confirmed deleted); a late edit must not resurrect them.
const deletedTaskIds = new Set();
// Subset of the above confirmed gone by the server (another client's delete, a purge): a failed
// local delete must never restore these.
const confirmedDeletedIds = new Set();

// Whether a task was deleted locally (pending or confirmed) this session.
export function isTaskDeleted(id) {
  return deletedTaskIds.has(id);
}

export async function resolveId(id) {
  if (createdIds.has(id)) return createdIds.get(id);
  const pending = pendingCreates.get(id);
  if (!pending) {
    if (typeof id !== 'number' || id >= 0) return id;
    // A row created offline, still shown under its temporary id. Let a running replay finish
    // first, so this edit can't overtake older ones still queued for the same task, then use
    // the server id the sync recorded.
    const gen = sessionGen;
    if (data.syncPending) await syncDone;
    // Temporary ids restart for every account: never resolve one across a sign-out.
    if (gen !== sessionGen) throw new Error('Signed out');
    return offlineServerId(id) ?? id;
  }
  const real = await pending;
  return real ? real.id : id;
}

/*
 * Per-task edit pipeline. Each task keeps its last confirmed state plus the edits still in
 * flight; the visible row is always confirmed + pending edits, so a response or failure for
 * one edit never clobbers or resurrects another. Requests for one task run in order.
 */
const taskEdits = new Map(); // id -> { base, pending: [{ fields }], chain: Promise }

// Bumped on sign-out so continuations of the previous user's mutations become no-ops.
let sessionGen = 0;

function resetMutationState() {
  sessionGen++;
  endSelection();
  pendingCreates.clear();
  createdIds.clear();
  deletedTaskIds.clear();
  confirmedDeletedIds.clear();
  taskEdits.clear();
}

// Server state for a task arrived (event or refresh): it becomes the confirmed base and the
// pending edits are re-applied on top, so an earlier edit's broadcast can't undo a later one.
function reconcileTask(t) {
  // A row under a deleted parent went with it on the server, whatever this response says.
  if (deletedTaskIds.has(t.id) || deletedTaskIds.has(t.parent_id)) return;
  // A project we no longer have (deleted, or access revoked) shows nothing. A project that is
  // merely new here arrives with a project.upsert that refetches tasks.
  if (!data.projects.some((p) => p.id === t.project_id)) return;
  const edit = taskEdits.get(t.id);
  if (edit) {
    edit.base = t;
    projectTask(t.id);
  } else if (t.completed_at) {
    data.tasks = data.tasks.filter((x) => x.id !== t.id);
  } else {
    upsert(data.tasks, t);
  }
}

// Whether a mutation started under the current sign-in may still proceed.
export function mutationSession() {
  return sessionGen;
}

export function sessionValid(token) {
  return token === sessionGen;
}

// Confirmed state plus pending edits, without touching the list.
function projectedTask(id) {
  const edit = taskEdits.get(id);
  if (!edit) return null;
  let t = edit.base;
  for (const op of edit.pending) t = applyLocalTaskPatch(t, op.fields);
  // A subtask's project is its parent's; follow the parent's projected (or already applied) move.
  if (t.parent_id != null) {
    const parent = projectedTask(t.parent_id) ?? data.tasks.find((x) => x.id === t.parent_id);
    if (parent && parent.project_id !== t.project_id) t = { ...t, project_id: parent.project_id };
  }
  return t;
}

function projectTask(id) {
  const t = projectedTask(id);
  if (!t) return;
  if (deletedTaskIds.has(id)) return;
  if (t.completed_at) data.tasks = data.tasks.filter((x) => x.id !== id);
  else upsert(data.tasks, t);
  // Subtasks, at every level, live in their parent's project; follow a (pending or confirmed)
  // move locally so they don't vanish from both project lists. Re-projection after a failure
  // moves them back. Only a move does this: an ordinary edit leaves the subtree alone.
  const moved = data.tasks.some((c) => c.parent_id === id && c.project_id !== t.project_id);
  if (moved) followParent(id, t.project_id);
}

function followParent(parentId, projectId) {
  const children = new Map();
  for (const t of data.tasks) {
    if (t.parent_id == null) continue;
    if (!children.has(t.parent_id)) children.set(t.parent_id, []);
    children.get(t.parent_id).push(t);
  }
  if (!children.has(parentId)) return; // nothing below it: the common case for any edit
  const seen = new Set();
  const stack = [parentId];
  while (stack.length) {
    for (const child of children.get(stack.pop()) ?? []) {
      if (seen.has(child.id)) continue;
      seen.add(child.id);
      if (child.project_id !== projectId && taskEdits.has(child.id)) {
        projectTask(child.id); // its own projection picks up the parent's project
        continue;
      }
      child.project_id = projectId;
      // Keep walking even through a child already in place: its own children may not be.
      stack.push(child.id);
    }
  }
}

export async function addTask(fields) {
  const gen = sessionGen;
  if (fields.parent_id != null) fields = { ...fields, parent_id: await resolveId(fields.parent_id) };
  if (gen !== sessionGen) throw new Error('Signed out');
  // A subtask always lives in its parent's project (the server ignores project_id for it).
  const parentProject = fields.parent_id != null ? data.tasks.find((t) => t.id === fields.parent_id)?.project_id : null;
  const taskFields = { ...fields, project_id: parentProject ?? fields.project_id ?? inboxProject()?.id };
  const temp = createOfflineTask(taskFields, { userId: data.user?.id });
  upsert(data.tasks, temp);
  saveCurrentSnapshot();

  let settle;
  pendingCreates.set(temp.id, new Promise((r) => (settle = r)));
  try {
    const t = await api.post('/tasks', fields);
    if (gen !== sessionGen) {
      settle(null);
      return t;
    }
    // The SSE event may already have inserted the real row; replace the temp one either way.
    data.tasks = data.tasks.filter((x) => x.id !== temp.id);
    const gone = deletedTaskIds.has(temp.id) || deletedTaskIds.has(t.id) || (t.parent_id != null && deletedTaskIds.has(t.parent_id));
    if (gone) deletedTaskIds.add(t.id);
    else upsert(data.tasks, t);
    if (ui.openTaskId === temp.id) ui.openTaskId = t.id;
    if (ui.selectedIds.includes(temp.id)) {
      const parent = ui.selectedParents[temp.id];
      unselect([temp.id]);
      if (!ui.selectedIds.includes(t.id)) {
        ui.selectedIds = [...ui.selectedIds, t.id];
        ui.selectedParents[t.id] = parent ?? t.parent_id ?? null;
      }
    }
    createdIds.set(temp.id, t.id);
    saveCurrentSnapshot();
    settle(t);
    return t;
  } catch (err) {
    if (gen !== sessionGen) {
      settle(null);
      throw err;
    }
    if (!mutationOffline(err)) {
      data.tasks = data.tasks.filter((x) => x.id !== temp.id);
      unselect([temp.id]);
      saveCurrentSnapshot();
      settle(null);
      throw err;
    }
    if (deletedTaskIds.has(temp.id) || (temp.parent_id != null && deletedTaskIds.has(temp.parent_id))) {
      settle(null);
      return temp;
    }
    upsert(data.tasks, temp); // a refresh may have dropped the row while the POST was pending
    queueTaskCreate(temp);
    saveCurrentSnapshot();
    offlineToast();
    settle(temp);
    return temp;
  } finally {
    if (gen === sessionGen) pendingCreates.delete(temp.id);
  }
}

export async function updateTask(id, fields) {
  const gen = sessionGen;
  id = await resolveId(id);
  if (gen !== sessionGen) throw new Error('Signed out');
  let edit = taskEdits.get(id);
  const existing = edit ? edit.base : data.tasks.find((task) => task.id === id);
  if (!existing) {
    // Not in the main list (e.g. a completed task): nothing to show optimistically.
    const t = await api.patch(`/tasks/${id}`, fields);
    if (gen !== sessionGen) return t;
    if (deletedTaskIds.has(t.id) || deletedTaskIds.has(t.parent_id)) return t;
    if (!data.projects.some((p) => p.id === t.project_id)) return t;
    reconcileTask(t);
    saveCurrentSnapshot();
    bus.dispatchEvent(new CustomEvent('task-updated', { detail: t }));
    return t;
  }

  if (!edit) {
    edit = { base: existing, pending: [], chain: Promise.resolve() };
    taskEdits.set(id, edit);
  }
  const op = { fields };
  edit.pending.push(op);
  projectTask(id);

  const settle = () => {
    edit.pending = edit.pending.filter((x) => x !== op);
    projectTask(id);
    // Keep the confirmed state around while a delete is pending so its rollback can use it.
    if (!edit.pending.length && !deletedTaskIds.has(id)) taskEdits.delete(id);
    saveCurrentSnapshot();
  };

  const run = async () => {
    if (gen !== sessionGen) throw new Error('Signed out');
    try {
      const t = await api.patch(`/tasks/${id}`, fields);
      if (gen !== sessionGen) return t;
      edit.base = t;
      if (fields.completed === true && t.completed_at) dropCompletedChildren(id);
      settle();
      bus.dispatchEvent(new CustomEvent('task-updated', { detail: t }));
      if (fields.completed === true && (existing.repeat_rule || t.repeat_rule)) {
        await refreshTasks();
      }
      return t;
    } catch (err) {
      if (gen !== sessionGen) throw err;
      if (!mutationOffline(err)) {
        settle(); // drop just this edit; the confirmed state and other pending edits stay
        throw err;
      }
      // Queued for sync: treat it as applied to the confirmed state so it stays visible.
      edit.base = applyLocalTaskPatch(edit.base, fields);
      if (!deletedTaskIds.has(id)) queueTaskPatch(id, fields); // a queued delete would 404 it
      if (fields.completed === true) dropCompletedChildren(id);
      settle();
      offlineToast();
      return edit.base;
    }
  };
  const result = edit.chain.catch(() => {}).then(run);
  edit.chain = result;
  return result;
}

// Completing a parent completes its open subtasks on the server; mirror that locally so lists and
// counters don't wait on (or, with the event stream down, never get) the children's events.
function dropCompletedChildren(parentId) {
  data.tasks = data.tasks.filter((x) => x.parent_id !== parentId || taskEdits.has(x.id));
}

export async function completeTask(task, completed) {
  try {
    await updateTask(task.id, {
      completed,
      ...(completed ? { completed_on: todayStr() } : {})
    });
  } catch (e) {
    toast(e.message);
  }
}

// `parentId` lets callers holding a row the main list doesn't (a completed subtask) say whose
// cascade it belongs to, so a confirmed parent deletion suppresses this one's rollback.
export async function deleteTask(id, parentId = null) {
  const gen = sessionGen;
  id = await resolveId(id);
  if (gen !== sessionGen) throw new Error('Signed out');
  const parent =
    data.tasks.find((t) => t.id === id)?.parent_id ??
    taskEdits.get(id)?.base.parent_id ??
    ui.selectedParents[id] ??
    parentId;
  // Children hidden by an optimistic completion live only in their edit pipeline; include them.
  const hiddenChildren = [...taskEdits.entries()]
    .filter(([cid, e]) => e.base.parent_id === id && !data.tasks.some((t) => t.id === cid))
    .map(([cid, e]) => e.base);
  const removed = [...data.tasks.filter((t) => t.id === id || t.parent_id === id), ...hiddenChildren];
  deletedTaskIds.add(id);
  for (const t of removed) deletedTaskIds.add(t.id);
  data.tasks = data.tasks.filter((t) => t.id !== id && t.parent_id !== id);
  if (ui.openTaskId === id) ui.openTaskId = null;
  if (ui.swipedTaskId === id) ui.swipedTaskId = null;
  // Everything this delete takes with it, including selected completed children only the selection knows about.
  const selectedChildren = ui.selectedIds.filter((x) => ui.selectedParents[x] === id);
  const removedIds = [...new Set([id, ...removed.map((t) => t.id), ...selectedChildren])];
  const selGen = ui.selectionGen;
  const wasSelected = ui.selecting ? removedIds.filter((x) => ui.selectedIds.includes(x)) : [];
  const selectedParents = Object.fromEntries(wasSelected.map((x) => [x, ui.selectedParents[x]]));
  unselect(removedIds);
  // Views holding their own task lists (e.g. a project's completed tasks) drop the row here.
  bus.dispatchEvent(new CustomEvent('task-deleted', { detail: { id } }));
  try {
    await api.del(`/tasks/${id}`);
    if (gen !== sessionGen) return;
    // The server has committed the delete: lists capped server-side can refill now.
    bus.dispatchEvent(new CustomEvent('task-delete-confirmed', { detail: { id } }));
  } catch (err) {
    if (gen !== sessionGen) throw err;
    if (!mutationOffline(err)) {
      // The server already confirmed it gone (another client, a purge), directly or through its
      // parent's cascade: nothing to put back.
      const confirmedGone = (t) => confirmedDeletedIds.has(t.id) || confirmedDeletedIds.has(t.parent_id);
      if (confirmedDeletedIds.has(id) || confirmedDeletedIds.has(parent)) return;
      // Restore the rows that were removed optimistically, unless a server event replaced them.
      deletedTaskIds.delete(id);
      for (const t of removed) if (!confirmedGone(t)) deletedTaskIds.delete(t.id);
      const current = new Set(data.tasks.map((t) => t.id));
      const ids = new Set(
        [id, ...removed.filter((t) => !confirmedGone(t)).map((t) => t.id)].filter(
          (tid) => !confirmedDeletedIds.has(tid)
        )
      );
      for (const tid of ids) {
        if (current.has(tid)) continue;
        // A row with edits in flight comes back from its pipeline (confirmed + pending), not the stale copy.
        if (taskEdits.has(tid)) projectTask(tid);
        else {
          const copy = removed.find((t) => t.id === tid);
          if (copy) data.tasks.push(copy);
        }
      }
      for (const tid of ids) {
        const e = taskEdits.get(tid);
        if (e && !e.pending.length) taskEdits.delete(tid);
      }
      if (wasSelected.length && ui.selecting && ui.selectionGen === selGen) {
        // Completed children are known only through the selection map; keep them unless they
        // or their parent are confirmed gone.
        const back = wasSelected.filter(
          (x) =>
            !ui.selectedIds.includes(x) &&
            !confirmedDeletedIds.has(x) &&
            !confirmedDeletedIds.has(selectedParents[x] ?? parent)
        );
        ui.selectedIds = [...ui.selectedIds, ...back];
        for (const x of back) ui.selectedParents[x] = selectedParents[x] ?? null;
      }
      saveCurrentSnapshot();
      bus.dispatchEvent(new CustomEvent('task-delete-failed', { detail: { id } }));
      // Edits confirmed while the rows were hidden (e.g. a reopened subtask) were dropped; refetch.
      refreshTasks().catch(() => {});
      throw err;
    }
    queueTaskDelete(id);
    offlineToast();
  }
  for (const t of removed) taskEdits.delete(t.id);
  saveCurrentSnapshot();
}

export async function addProject(fields) {
  try {
    const p = await api.post('/projects', fields);
    upsert(data.projects, p);
    saveCurrentSnapshot();
    return p;
  } catch (err) {
    if (!mutationOffline(err)) throw err;
    const p = createOfflineProject(fields, { userId: data.user?.id });
    queueProjectCreate(p);
    upsert(data.projects, p);
    saveCurrentSnapshot();
    offlineToast();
    return p;
  }
}

export async function importTemplate(templateId, fields = {}) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  const result = await api.post(`/templates/${encodeURIComponent(templateId)}/import`, fields);
  upsert(data.projects, result.project);
  await refreshTasks();
  saveCurrentSnapshot();
  return result;
}

export async function saveProjectAsTemplate(projectId, fields = {}) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  const template = await api.post('/templates', { project_id: projectId, ...fields });
  const i = data.templates.findIndex((t) => t.id === template.id);
  if (i >= 0) data.templates[i] = template;
  else data.templates = [...data.templates, template];
  return template;
}

export async function updateProject(id, fields) {
  try {
    const p = await api.patch(`/projects/${id}`, fields);
    upsert(data.projects, p);
    saveCurrentSnapshot();
    return p;
  } catch (err) {
    if (!mutationOffline(err)) throw err;
    const project = data.projects.find((p) => p.id === id);
    if (!project) throw err;
    const local = { ...project, ...fields };
    queueProjectPatch(id, fields);
    upsert(data.projects, local);
    saveCurrentSnapshot();
    offlineToast();
    return local;
  }
}

export async function deleteProject(id) {
  let res;
  try {
    res = await api.del(`/projects/${id}`);
  } catch (err) {
    if (!mutationOffline(err)) throw err;
    queueProjectDelete(id);
    offlineToast();
  }
  if (Array.isArray(res?.deleted)) {
    // The server says exactly which projects went; a child moved away meanwhile survives.
    for (const pid of res.deleted) dropProjectLocally(pid);
  } else {
    dropProjectLocally(id, { cascade: true });
  }
  saveCurrentSnapshot();
}

export async function reorderProjects(items) {
  // Optimistic: apply the new tree locally, reconcile with the server after.
  const byId = new Map(items.map((i) => [i.id, i]));
  for (const p of data.projects) {
    const it = byId.get(p.id);
    if (it) {
      p.parent_id = it.parent_id;
      p.sort_order = it.sort_order;
    }
  }
  data.projects.sort(
    (a, b) => b.is_inbox - a.is_inbox || a.sort_order - b.sort_order || a.id - b.id
  );
  saveCurrentSnapshot();
  try {
    await api.post('/projects/reorder', { items });
  } catch (e) {
    if (mutationOffline(e)) {
      queueProjectReorder(items);
      offlineToast();
      return;
    }
    toast(e.message);
    await refreshProjects();
  }
}

export async function shareProject(id, email) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  const p = await api.post(`/projects/${id}/share`, { email });
  upsert(data.projects, p);
  saveCurrentSnapshot();
  return p;
}

export async function shareProjects(projectIds, email) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  const result = await api.post('/projects/share-bulk', { email, project_ids: projectIds });
  for (const p of result.projects ?? []) upsert(data.projects, p);
  saveCurrentSnapshot();
  return result;
}

export async function removeMember(projectId, userId) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  const p = await api.del(`/projects/${projectId}/members/${userId}`);
  if (userId === data.user.id) {
    data.projects = data.projects.filter((x) => x.id !== projectId);
    data.tasks = data.tasks.filter((t) => t.project_id !== projectId);
    if (ui.view === 'project' && ui.projectId === projectId) navigate('projects');
  } else {
    upsert(data.projects, p);
  }
  saveCurrentSnapshot();
}

export async function reportContent(kind, targetId, reason, details = '') {
  if (!requireOnlineAction()) throw new Error('Connection required');
  return api.post('/reports', { kind, target_id: targetId, reason, details });
}

export async function blockUser(userId) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  const session = mutationSession();
  const res = await api.post('/blocks', { user_id: userId });
  const removed = new Set(res.removed_projects ?? []);
  if (removed.size && sessionValid(session) && data.user) {
    // Projects the blocked person owns are gone for us; ours just lose a member.
    for (const p of [...data.projects]) {
      if (!removed.has(p.id)) continue;
      if (p.owner_id === data.user.id) p.members = (p.members ?? []).filter((m) => m.id !== userId);
      else dropProjectLocally(p.id);
    }
    saveCurrentSnapshot();
  }
  return res;
}

export function listBlockedUsers() {
  return api.get('/blocks');
}

export async function unblockUser(userId) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  return api.del(`/blocks/${userId}`);
}

export async function deleteAccount(password) {
  if (!requireOnlineAction()) throw new Error('Connection required');
  await request('DELETE', '/auth/me', { password });
  clearLocalSession();
}

export async function signOut() {
  if (isTauri) {
    // Forget the sign-in locally first, so quitting during a slow logout can't bring
    // it back on relaunch; then end the session on the server, bounded.
    const token = sessionToken();
    clearLocalSession();
    if (!token) return;
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), 5000);
    await fetch(apiUrl('/auth/logout'), {
      method: 'POST',
      headers: { 'X-TooDue-Client': 'native', Authorization: 'Bearer ' + token },
      signal: abort.signal
    })
      .catch(() => {})
      .finally(() => clearTimeout(timer));
    return;
  }
  try {
    await api.post('/auth/logout');
  } catch {}
  clearLocalSession();
}

function clearLocalSession() {
  // The macOS app's Keychain delete is async; if it fails, native.js retries it at the
  // next launch and won't reuse the old token meanwhile.
  Promise.resolve(setSessionToken(null)).catch((err) => {
    console.error(err);
    toast("Signed out, but the Keychain couldn't remove your sign-in yet. TooDue will retry at its next launch.");
  });
  disconnectSSE();
  clearOfflineState();
  resetMutationState();
  data.user = null;
  data.projects = [];
  data.tasks = [];
  data.ready = false;
  data.offline = false;
  data.syncPending = false;
  navigate('today');
}
