const SNAPSHOT_KEY = 'toodue.offline.snapshot.v1';
const QUEUE_KEY = 'toodue.offline.queue.v1';
const TEMP_ID_KEY = 'toodue.offline.nextTempId.v1';
// Temp id -> server id for creates acknowledged by a replay that hasn't finished yet, so a retry
// can still resolve edits queued against the temporary id.
const ID_MAP_KEY = 'toodue.offline.idMap.v1';
// Bumped on sign-out: a replay still running for the previous account must stop writing.
const EPOCH_KEY = 'toodue.offline.epoch.v1';

function storageOrDefault(storage) {
  return storage ?? globalThis.localStorage;
}

function safeJsonParse(raw, fallback) {
  if (!raw) return fallback;
  try {
    return JSON.parse(raw);
  } catch {
    return fallback;
  }
}

export function createMemoryStorage() {
  const values = new Map();
  return {
    getItem: (key) => (values.has(key) ? values.get(key) : null),
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
    clear: () => values.clear()
  };
}

export function loadSnapshot(storage) {
  return safeJsonParse(storageOrDefault(storage).getItem(SNAPSHOT_KEY), null);
}

export function saveSnapshot({ user, projects, tasks }, storage) {
  storageOrDefault(storage).setItem(SNAPSHOT_KEY, JSON.stringify({ user, projects, tasks }));
}

export function clearOfflineState(storage) {
  const s = storageOrDefault(storage);
  s.removeItem(SNAPSHOT_KEY);
  s.removeItem(QUEUE_KEY);
  s.removeItem(TEMP_ID_KEY);
  s.removeItem(ID_MAP_KEY);
  s.setItem(EPOCH_KEY, String(Number(s.getItem(EPOCH_KEY) || 0) + 1));
}

export function loadQueue(storage) {
  return safeJsonParse(storageOrDefault(storage).getItem(QUEUE_KEY), []);
}

export function saveQueue(queue, storage) {
  storageOrDefault(storage).setItem(QUEUE_KEY, JSON.stringify(queue));
}

let seqCounter = 0;
function newSeq() {
  seqCounter += 1;
  return `${Date.now().toString(36)}-${seqCounter}-${Math.random().toString(36).slice(2, 8)}`;
}

function push(queue, op) {
  queue.push({ ...op, seq: newSeq() });
}

// A create that replay has already sent can't absorb later edits; those must queue separately.
function pendingCreate(queue, type, id) {
  return queue.find((op) => op.type === type && op.tempId === id && !op.inFlight);
}

const isTempId = (id) => typeof id === 'number' && id < 0;

// The pending create an edit can be folded into, or null when the edit must queue on its own:
// edits already queued after the create must keep their order, and the create can't point at a
// temporary project or task that is only created later in the queue.
function mergeTarget(queue, type, id, body) {
  const create = pendingCreate(queue, type, id);
  if (!create) return null;
  const index = queue.indexOf(create);
  if (queue.slice(index + 1).some((op) => op.id === id)) return null;
  for (const ref of [body?.project_id, body?.parent_id]) {
    if (!isTempId(ref)) continue;
    const refIndex = queue.findIndex((op) => op.tempId === ref && op.type.endsWith('.create'));
    if (refIndex > index) return null;
  }
  return create;
}

// The persisted temp-id -> server-id map, ignoring anything malformed.
function loadIdMap(storage) {
  const raw = safeJsonParse(storageOrDefault(storage).getItem(ID_MAP_KEY), []);
  const pairs = Array.isArray(raw) ? raw : [];
  return new Map(
    pairs.filter(
      (p) => Array.isArray(p) && p.length === 2 && Number.isInteger(p[0]) && Number.isInteger(p[1])
    )
  );
}

/** The server id an offline-created item got when it synced, if it has. */
export function offlineServerId(tempId, storage) {
  if (typeof tempId !== 'number' || tempId >= 0) return undefined;
  return loadIdMap(storage).get(tempId);
}

export function hasQueuedOperations(storage) {
  return loadQueue(storage).length > 0;
}

export function nextTempId(storage) {
  const s = storageOrDefault(storage);
  const current = Number(s.getItem(TEMP_ID_KEY) || '-1');
  s.setItem(TEMP_ID_KEY, String(current - 1));
  return current;
}

export function createOfflineTask(fields, { userId, now = new Date().toISOString(), tempId } = {}) {
  return {
    id: tempId ?? nextTempId(),
    project_id: fields.project_id,
    parent_id: fields.parent_id ?? null,
    creator_id: userId,
    name: fields.name ?? '',
    description: fields.description ?? '',
    due_date: fields.due_date ?? null,
    due_time: fields.due_time ?? null,
    deadline: fields.deadline ?? null,
    repeat_rule: fields.repeat_rule ?? null,
    priority: fields.priority ?? 4,
    completed_at: null,
    sort_order: 0,
    created_at: now,
    updated_at: now,
    comment_count: 0,
    attachment_count: 0,
    subtask_count: 0,
    subtask_done_count: 0,
    _offline: true,
    _offlineBody: { ...fields }
  };
}

function taskCreateBody(task) {
  if (task._offlineBody) return { ...task._offlineBody };

  const body = {
    project_id: task.project_id,
    name: task.name
  };
  for (const key of [
    'parent_id',
    'description',
    'due_date',
    'due_time',
    'deadline',
    'repeat_rule',
    'priority',
    'sort_order'
  ]) {
    if (task[key] !== undefined && task[key] !== null && task[key] !== '') body[key] = task[key];
  }
  return body;
}

export function queueTaskCreate(task, storage) {
  const queue = loadQueue(storage);
  push(queue, { type: 'task.create', tempId: task.id, body: taskCreateBody(task) });
  saveQueue(queue, storage);
}

export function queueTaskPatch(id, body, storage) {
  const queue = loadQueue(storage);
  const create = mergeTarget(queue, 'task.create', id, body);
  if (create) {
    if (body.completed === true) {
      // Never synced and done already: skip it entirely, unless it has subtasks, which the
      // server must create and then complete along with it.
      const hasSubtasks = queue.some((op) => op.type === 'task.create' && op.body?.parent_id === id);
      if (!hasSubtasks) {
        saveQueue(dropTaskOps(queue, new Set([id])), storage);
        return;
      }
      push(queue, { type: 'task.patch', id, body });
      saveQueue(queue, storage);
      return;
    }
    const { completed, completed_on, ...createFields } = body;
    create.body = { ...create.body, ...createFields };
    if (createFields.due_date === null) {
      delete create.body.due_time;
      delete create.body.repeat_rule;
    }
  } else {
    push(queue, { type: 'task.patch', id, body });
  }
  saveQueue(queue, storage);
}

export function queueTaskDelete(id, storage) {
  const queue = loadQueue(storage);
  if (pendingCreate(queue, 'task.create', id)) {
    saveQueue(dropTaskOps(queue, new Set([id])), storage);
  } else {
    push(queue, { type: 'task.delete', id });
    saveQueue(queue, storage);
  }
}

export function queueProjectCreate(project, storage) {
  const queue = loadQueue(storage);
  const body = { name: project.name };
  if (project.color) body.color = project.color;
  if (project.parent_id != null) body.parent_id = project.parent_id;
  push(queue, { type: 'project.create', tempId: project.id, body });
  saveQueue(queue, storage);
}

export function queueProjectPatch(id, body, storage) {
  const queue = loadQueue(storage);
  // Moves stay in order as their own operations: folding one into an earlier create can turn
  // a later, valid move into a loop of nested projects on the server.
  const create = 'parent_id' in body ? null : mergeTarget(queue, 'project.create', id, body);
  if (create) create.body = { ...create.body, ...body };
  else push(queue, { type: 'project.patch', id, body });
  saveQueue(queue, storage);
}

// Drag-and-drop reordering made offline: replayed as one reorder request, since PATCH can't
// change a project's sort order.
export function queueProjectReorder(items, storage) {
  const queue = loadQueue(storage);
  push(queue, {
    type: 'project.reorder',
    items: items.map(({ id, parent_id, sort_order }) => ({ id, parent_id: parent_id ?? null, sort_order }))
  });
  saveQueue(queue, storage);
}

// The reorder endpoint takes at most this many items per request.
const REORDER_BATCH = 500;

export function queueProjectDelete(id, storage) {
  const queue = loadQueue(storage);
  if (pendingCreate(queue, 'project.create', id) && !hasOutsideReferences(queue, unsyncedSubtree(queue, id), id)) {
    saveQueue(dropUnsyncedProject(queue, id), storage);
  } else {
    // Already sent, or other queued work moved into it: create it, then delete it for real so
    // the server cascades exactly what is inside it at that point.
    push(queue, { type: 'project.delete', id });
    saveQueue(queue, storage);
  }
}

// Drops every queued operation on the given unsynced tasks and their unsynced subtasks.
function dropTaskOps(queue, taskIds) {
  const ids = new Set(taskIds);
  let grew = true;
  while (grew) {
    grew = false;
    for (const op of queue) {
      if (op.type === 'task.create' && !op.inFlight && !ids.has(op.tempId) && ids.has(op.body?.parent_id)) {
        ids.add(op.tempId);
        grew = true;
      }
    }
  }
  return queue.filter((op) => {
    if (op.type === 'task.create') return op.inFlight || !ids.has(op.tempId);
    if (op.type === 'task.patch' || op.type === 'task.delete') return !ids.has(op.id);
    return true;
  });
}

// Deleting a project that was never synced: its create, and everything queued inside it
// (unsynced sub-projects, their tasks, edits to those), can never be replayed, so drop them all.
function unsyncedSubtree(queue, id) {
  const projects = new Set([id]);
  let grew = true;
  while (grew) {
    grew = false;
    for (const op of queue) {
      if (op.type === 'project.create' && !op.inFlight && !projects.has(op.tempId) && projects.has(op.body?.parent_id)) {
        projects.add(op.tempId);
        grew = true;
      }
    }
  }
  return projects;
}

// Unsynced tasks inside the subtree. A subtask lives wherever its parent does (the server
// derives it), so follow unsynced parents rather than trusting the subtask's own project_id.
function unsyncedTasksIn(queue, projects) {
  const creates = new Map(queue.filter((op) => op.type === 'task.create').map((op) => [op.tempId, op]));
  const projectOf = (op, seen = new Set()) => {
    const parent = creates.get(op.body?.parent_id);
    if (parent && !seen.has(op.tempId)) return projectOf(parent, seen.add(op.tempId));
    return op.body?.project_id;
  };
  return new Set([...creates.values()].filter((op) => projects.has(projectOf(op))).map((op) => op.tempId));
}

// True when a queued move crosses the subtree's edge: something moved in (discarding would
// leave the move pointing at an id that will never exist) or something moved out (discarding
// would lose it). Either way the server must replay the moves and then cascade the delete.
function hasOutsideReferences(queue, projects, root) {
  // The project being discarded can be moved or reordered anywhere: it goes either way.
  const crosses = (id, parentId) => id !== root && projects.has(parentId) !== projects.has(id);
  const tasks = unsyncedTasksIn(queue, projects);
  return queue.some((op) => {
    if (op.type === 'task.patch' && op.body?.project_id !== undefined) {
      return projects.has(op.body.project_id) !== tasks.has(op.id);
    }
    if (op.type === 'project.patch' && op.body?.parent_id !== undefined) {
      return crosses(op.id, op.body.parent_id);
    }
    if (op.type === 'project.reorder') {
      return op.items.some((item) => crosses(item.id, item.parent_id));
    }
    return false;
  });
}

function dropUnsyncedProject(queue, id) {
  const projects = unsyncedSubtree(queue, id);
  const tasks = unsyncedTasksIn(queue, projects);
  return dropTaskOps(queue, tasks)
    .filter((op) => {
      if (op.type === 'project.create') return op.inFlight || !projects.has(op.tempId);
      if (op.type === 'project.patch' || op.type === 'project.delete') return !projects.has(op.id);
      return true;
    })
    .map((op) =>
      op.type === 'project.reorder' ? { ...op, items: op.items.filter((item) => !projects.has(item.id)) } : op
    )
    .filter((op) => op.type !== 'project.reorder' || op.items.length);
}

export function createOfflineProject(fields, { userId, now = new Date().toISOString(), tempId } = {}) {
  return {
    id: tempId ?? nextTempId(),
    name: fields.name ?? '',
    color: fields.color ?? 'slate',
    parent_id: fields.parent_id ?? null,
    owner_id: userId,
    is_inbox: 0,
    sort_order: 0,
    created_at: now,
    active_count: 0,
    members: []
  };
}

function remapQueuedOp(op, idMap) {
  const mapId = (id) => (id == null ? id : (idMap.get(id) ?? id));
  switch (op.type) {
    case 'task.create':
      return {
        ...op,
        body: {
          ...op.body,
          ...(op.body.project_id !== undefined ? { project_id: mapId(op.body.project_id) } : {}),
          ...(op.body.parent_id !== undefined ? { parent_id: mapId(op.body.parent_id) } : {})
        }
      };
    case 'task.patch':
      return {
        ...op,
        id: mapId(op.id),
        body: {
          ...op.body,
          ...(op.body?.project_id !== undefined ? { project_id: mapId(op.body.project_id) } : {})
        }
      };
    case 'task.delete':
      return { ...op, id: mapId(op.id) };
    case 'project.create':
      return {
        ...op,
        body: {
          ...op.body,
          ...(op.body?.parent_id !== undefined ? { parent_id: mapId(op.body.parent_id) } : {})
        }
      };
    case 'project.patch':
      return {
        ...op,
        id: mapId(op.id),
        body: {
          ...op.body,
          ...(op.body?.parent_id !== undefined ? { parent_id: mapId(op.body.parent_id) } : {})
        }
      };
    case 'project.delete':
      return { ...op, id: mapId(op.id) };
    case 'project.reorder':
      return {
        ...op,
        items: op.items.map((item) => ({ ...item, id: mapId(item.id), parent_id: mapId(item.parent_id) }))
      };
    default:
      return op;
  }
}

// Queues written by older versions can hold a time or repeat on a create whose date was cleared.
function normalizeCreateBody(body) {
  if (body?.due_date) return body;
  const { due_time, repeat_rule, ...rest } = body ?? {};
  return rest;
}

// `ctx.signedOut()` says the queue changed hands mid-operation; `ctx.progress(items)` records
// what's left of a multi-request reorder so a retry resumes there.
async function replayOperation(op, client, idMap, ctx = {}) {
  const stillOurs = () => {
    if (ctx.signedOut?.()) throw new Error('Signed out');
  };
  let mapped = remapQueuedOp(op, idMap);
  // Older versions queued offline reorders as PATCHes, which can't change sort order: send
  // them as the reorder they were.
  if (mapped.type === 'project.patch' && mapped.body?.sort_order !== undefined) {
    const { sort_order, parent_id, ...rest } = mapped.body;
    if (Object.keys(rest).filter((k) => k !== 'id').length) {
      await client.request('PATCH', `/projects/${mapped.id}`, rest);
      stillOurs();
    }
    mapped = { type: 'project.reorder', items: [{ id: mapped.id, parent_id: parent_id ?? null, sort_order }] };
  }
  if (mapped.type === 'task.create') mapped.body = normalizeCreateBody(mapped.body);
  switch (mapped.type) {
    case 'task.create': {
      const created = await client.request('POST', '/tasks', mapped.body);
      if (mapped.tempId !== undefined && created?.id !== undefined) idMap.set(mapped.tempId, created.id);
      return;
    }
    case 'task.patch':
      await client.request('PATCH', `/tasks/${mapped.id}`, mapped.body);
      return;
    case 'task.delete':
      await client.request('DELETE', `/tasks/${mapped.id}`);
      return;
    case 'project.create': {
      const created = await client.request('POST', '/projects', mapped.body);
      if (mapped.tempId !== undefined && created?.id !== undefined) idMap.set(mapped.tempId, created.id);
      return;
    }
    case 'project.patch':
      await client.request('PATCH', `/projects/${mapped.id}`, mapped.body);
      return;
    case 'project.delete':
      await client.request('DELETE', `/projects/${mapped.id}`);
      return;
    case 'project.reorder':
      for (let i = 0; i < mapped.items.length; i += REORDER_BATCH) {
        if (i > 0) stillOurs();
        try {
          await client.request('POST', '/projects/reorder', { items: mapped.items.slice(i, i + REORDER_BATCH) });
        } catch (err) {
          // Rejected as stale (a project was deleted or shared access removed meanwhile): the
          // order is cosmetic, so skip it rather than block everything queued after it.
          if ([400, 403, 404].includes(err?.status)) return;
          throw err;
        }
        if (i + REORDER_BATCH < mapped.items.length) {
          stillOurs();
          ctx.progress?.(mapped.items.slice(i + REORDER_BATCH));
        }
      }
      return;
    default:
      throw new Error(`Unknown offline operation: ${mapped.type}`);
  }
}

export async function replayQueuedOperations(client, storage) {
  // Pin the account now: a replay that waits for the lock must not process a queue written
  // after a sign-out and a new sign-in.
  const epoch = storageOrDefault(storage).getItem(EPOCH_KEY);
  // The queue is shared by every open tab: only one may replay it at a time.
  const locks = storage ? null : globalThis.navigator?.locks;
  if (locks) {
    return locks.request('toodue-offline-replay', () => replayLocked(client, storage, epoch));
  }
  return replayLocked(client, storage, epoch);
}

async function replayLocked(client, storage, epoch) {
  const s = storageOrDefault(storage);
  const signedOut = () => s.getItem(EPOCH_KEY) !== epoch;
  if (signedOut()) return { replayed: 0 };

  let replayed = 0;
  const initial = loadQueue(storage);
  if (initial.length) {
    // A flag left by an interrupted replay means that request may not have landed: send it
    // again. Older queues have no sequence ids; give every op one to acknowledge it by.
    saveQueue(initial.map(({ inFlight, ...op }) => (op.seq ? op : { ...op, seq: newSeq() })), storage);
    replayed = await drain(client, storage, signedOut);
    if (signedOut()) return { replayed };
  }
  // Also when the queue was already empty: another tab may have replayed it while we waited.
  await client.refresh?.();
  // An edit that failed during the refresh may have queued more work: send it now.
  if (!signedOut() && loadQueue(storage).length) {
    const more = await replayLocked(client, storage, epoch);
    return { replayed: replayed + more.replayed };
  }
  return { replayed };
}

async function drain(client, storage, signedOut) {
  const s = storageOrDefault(storage);
  const idMap = loadIdMap(storage);
  let replayed = 0;
  for (;;) {
    // Re-read each time: edits can be queued while a request is in flight.
    const queue = loadQueue(storage);
    const op = queue[0];
    if (!op) break;
    // A create whose server id was saved, but whose acknowledgement wasn't (the app stopped in
    // between), already exists: don't create it twice.
    const done = op.type.endsWith('.create') && idMap.has(op.tempId);
    if (!done) {
      op.inFlight = true;
      saveQueue(queue, storage);
      try {
        await replayOperation(op, client, idMap, {
          signedOut,
          progress: (items) => {
            const current = loadQueue(storage);
            for (const item of current) if (item.seq === op.seq) item.items = items;
            saveQueue(current, storage);
          }
        });
      } catch (err) {
        if (signedOut()) throw err;
        const current = loadQueue(storage);
        for (const item of current) if (item.seq === op.seq) delete item.inFlight;
        saveQueue(current, storage);
        throw err;
      }
      if (signedOut()) return replayed; // the queue now belongs to someone else
      replayed += 1;
    }
    // Acknowledge against the current queue, keeping anything queued meanwhile, and persist
    // resolved server ids so a later failure doesn't leave dangling negative temp ids. The id
    // map is kept until sign-out: the UI may still show (and edit) temporary rows.
    s.setItem(ID_MAP_KEY, JSON.stringify([...idMap]));
    const current = loadQueue(storage).filter((item) => item.seq !== op.seq);
    saveQueue(current.map((item) => remapQueuedOp(item, idMap)), storage);
  }
  return replayed;
}
