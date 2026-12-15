import test from 'node:test';
import assert from 'node:assert/strict';
import {
  createMemoryStorage,
  loadSnapshot,
  saveSnapshot,
  createOfflineProject,
  createOfflineTask,
  queueProjectCreate,
  queueTaskCreate,
  queueTaskPatch,
  queueTaskDelete,
  queueProjectDelete,
  queueProjectPatch,
  queueProjectReorder,
  replayQueuedOperations,
  clearOfflineState,
  offlineServerId
} from './offlineStore.js';

// The queue as stored, without the per-operation sequence ids.
const queued = (storage) =>
  JSON.parse(storage.getItem('toodue.offline.queue.v1')).map(({ seq, ...op }) => op);

test('snapshot persists user, projects, and tasks for offline boot', () => {
  const storage = createMemoryStorage();
  const snapshot = {
    user: { id: 7, name: 'Dustin', email: 'dustin@example.com' },
    projects: [{ id: 1, name: 'Inbox', is_inbox: 1 }],
    tasks: [{ id: 11, project_id: 1, name: 'Cached task' }]
  };

  saveSnapshot(snapshot, storage);

  assert.deepEqual(loadSnapshot(storage), snapshot);
});

test('queueTaskCreate creates a local task and replay posts it before refreshing', async () => {
  const storage = createMemoryStorage();
  const localTask = createOfflineTask(
    {
      project_id: 1,
      name: 'Buy milk',
      due_date: '2026-07-03',
      repeat_rule: 'weekly'
    },
    { userId: 7, now: '2026-07-03T12:00:00.000Z', tempId: -1 }
  );
  assert.equal(localTask.repeat_rule, 'weekly');

  queueTaskCreate(localTask, storage);

  const calls = [];
  await replayQueuedOperations(
    {
      request: async (method, path, body) => {
        calls.push({ method, path, body });
        return { id: 99, ...body };
      },
      refresh: async () => calls.push({ method: 'REFRESH' })
    },
    storage
  );

  assert.deepEqual(calls, [
    {
      method: 'POST',
      path: '/tasks',
      body: {
        project_id: 1,
        name: 'Buy milk',
        due_date: '2026-07-03',
        repeat_rule: 'weekly'
      }
    },
    { method: 'REFRESH' }
  ]);
  assert.equal(storage.getItem('toodue.offline.queue.v1'), '[]');
});

test('patching an unsynced local task merges into the pending create instead of queueing PATCH', () => {
  const storage = createMemoryStorage();
  const localTask = createOfflineTask(
    { project_id: 1, name: 'Draft', priority: 4 },
    { userId: 7, now: '2026-07-03T12:00:00.000Z', tempId: -5 }
  );
  queueTaskCreate(localTask, storage);

  queueTaskPatch(-5, { name: 'Draft edited', priority: 1 }, storage);

  assert.deepEqual(queued(storage), [
    {
      type: 'task.create',
      tempId: -5,
      body: { project_id: 1, name: 'Draft edited', priority: 1 }
    }
  ]);
});

test('deleting an unsynced local task removes the pending create', () => {
  const storage = createMemoryStorage();
  const localTask = createOfflineTask(
    { project_id: 1, name: 'Never mind' },
    { userId: 7, now: '2026-07-03T12:00:00.000Z', tempId: -2 }
  );
  queueTaskCreate(localTask, storage);

  queueTaskDelete(-2, storage);

  assert.equal(storage.getItem('toodue.offline.queue.v1'), '[]');
});

test('completing an unsynced local task removes the pending create', () => {
  const storage = createMemoryStorage();
  const localTask = createOfflineTask(
    { project_id: 1, name: 'Already done' },
    { userId: 7, now: '2026-07-03T12:00:00.000Z', tempId: -3 }
  );
  queueTaskCreate(localTask, storage);

  queueTaskPatch(-3, { completed: true }, storage);

  assert.equal(storage.getItem('toodue.offline.queue.v1'), '[]');
});

test('replay stops and preserves queue when a request fails', async () => {
  const storage = createMemoryStorage();
  queueTaskPatch(10, { completed: true }, storage);

  await assert.rejects(
    replayQueuedOperations(
      {
        request: async () => {
          throw new Error('still offline');
        },
        refresh: async () => {
          throw new Error('should not refresh');
        }
      },
      storage
    ),
    /still offline/
  );

  assert.deepEqual(queued(storage), [
    { type: 'task.patch', id: 10, body: { completed: true } }
  ]);
});

test('partial replay persists resolved server ids onto remaining queued operations', async () => {
  const storage = createMemoryStorage();
  const project = createOfflineProject(
    { name: 'Trip', color: 'sky', parent_id: 5 },
    { userId: 7, now: '2026-07-03T12:00:00.000Z', tempId: -10 }
  );
  queueProjectCreate(project, storage);
  const task = createOfflineTask(
    { project_id: -10, name: 'Pack passport' },
    { userId: 7, now: '2026-07-03T12:00:00.000Z', tempId: -11 }
  );
  queueTaskCreate(task, storage);

  let attempt = 0;
  await assert.rejects(
    replayQueuedOperations(
      {
        request: async (method, path, body) => {
          attempt += 1;
          if (attempt === 1) {
            assert.equal(method, 'POST');
            assert.equal(path, '/projects');
            assert.deepEqual(body, { name: 'Trip', color: 'sky', parent_id: 5 });
            return { id: 42, ...body };
          }
          throw new Error('dropped connection');
        }
      },
      storage
    ),
    /dropped connection/
  );

  assert.deepEqual(queued(storage), [
    { type: 'task.create', tempId: -11, body: { project_id: 42, name: 'Pack passport' } }
  ]);
});

test('edits made while a create is in flight are queued, not lost', async () => {
  const storage = createMemoryStorage();
  queueTaskCreate(
    createOfflineTask({ project_id: 1, name: 'Draft' }, { userId: 7, tempId: -20 }),
    storage
  );
  const sent = [];
  await replayQueuedOperations(
    {
      request: async (method, path, body) => {
        sent.push([method, path, body]);
        // The user renames the task while its POST is still on the wire.
        if (sent.length === 1) queueTaskPatch(-20, { name: 'Draft renamed' }, storage);
        return method === 'POST' ? { id: 99 } : {};
      }
    },
    storage
  );
  assert.deepEqual(sent, [
    ['POST', '/tasks', { project_id: 1, name: 'Draft' }],
    ['PATCH', '/tasks/99', { name: 'Draft renamed' }]
  ]);
  assert.deepEqual(queued(storage), []);
});

test('deleting an unsynced project drops its unsynced sub-projects, tasks and their edits', () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'Parent' }, { userId: 7, tempId: -1 }), storage);
  queueProjectCreate(createOfflineProject({ name: 'Child', parent_id: -1 }, { userId: 7, tempId: -2 }), storage);
  queueTaskCreate(createOfflineTask({ project_id: -2, name: 'Inside' }, { userId: 7, tempId: -3 }), storage);
  queueTaskCreate(createOfflineTask({ project_id: 1, parent_id: -3, name: 'Sub' }, { userId: 7, tempId: -4 }), storage);
  queueTaskPatch(10, { name: 'Unrelated' }, storage);

  queueProjectDelete(-1, storage);

  assert.deepEqual(queued(storage), [{ type: 'task.patch', id: 10, body: { name: 'Unrelated' } }]);
});

test('replay drops a time or repeat left on a dateless create by an older version', async () => {
  const storage = createMemoryStorage();
  storage.setItem(
    'toodue.offline.queue.v1',
    JSON.stringify([
      { type: 'task.create', tempId: -1, body: { project_id: 1, name: 'Old', due_time: '09:00', repeat_rule: 'daily' } }
    ])
  );
  const sent = [];
  await replayQueuedOperations(
    { request: async (method, path, body) => (sent.push(body), { id: 5 }) },
    storage
  );
  assert.deepEqual(sent, [{ project_id: 1, name: 'Old' }]);
});

test('a failed create keeps later edits in order on retry', async () => {
  const storage = createMemoryStorage();
  queueTaskCreate(createOfflineTask({ project_id: 1, name: 'A' }, { userId: 7, tempId: -30 }), storage);
  await assert.rejects(
    replayQueuedOperations(
      {
        request: async () => {
          queueTaskPatch(-30, { name: 'B' }, storage); // edit during the failing POST
          throw new Error('offline');
        }
      },
      storage
    ),
    /offline/
  );
  queueTaskPatch(-30, { name: 'C' }, storage); // must not fold into the create ahead of "B"
  const sent = [];
  await replayQueuedOperations(
    { request: async (method, path, body) => (sent.push([method, path, body]), { id: 7 }) },
    storage
  );
  assert.deepEqual(sent.at(-1), ['PATCH', '/tasks/7', { name: 'C' }]);
});

test('moving an unsynced project under a later unsynced project queues the move after both', async () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'A' }, { userId: 7, tempId: -40 }), storage);
  queueProjectCreate(createOfflineProject({ name: 'B' }, { userId: 7, tempId: -41 }), storage);
  queueProjectPatch(-40, { parent_id: -41 }, storage);
  const sent = [];
  let next = 100;
  await replayQueuedOperations(
    { request: async (method, path, body) => (sent.push([method, path, body]), { id: next++ }) },
    storage
  );
  assert.deepEqual(sent, [
    ['POST', '/projects', { name: 'A', color: 'slate' }],
    ['POST', '/projects', { name: 'B', color: 'slate' }],
    ['PATCH', '/projects/100', { parent_id: 101 }]
  ]);
});

test('deleting an unsynced project that synced work moved into is created, then deleted', async () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'Temp' }, { userId: 7, tempId: -50 }), storage);
  queueTaskPatch(12, { project_id: -50 }, storage);
  queueTaskPatch(12, { project_id: 3 }, storage); // moved back out before the delete
  queueProjectDelete(-50, storage);
  const sent = [];
  await replayQueuedOperations(
    { request: async (method, path, body) => (sent.push([method, path, body]), { id: 60 }) },
    storage
  );
  assert.deepEqual(sent, [
    ['POST', '/projects', { name: 'Temp', color: 'slate' }],
    ['PATCH', '/tasks/12', { project_id: 60 }],
    ['PATCH', '/tasks/12', { project_id: 3 }],
    ['DELETE', '/projects/60', undefined]
  ]);
});

test('a retry resolves edits queued against a create acknowledged by an earlier failed replay', async () => {
  const storage = createMemoryStorage();
  queueTaskCreate(createOfflineTask({ project_id: 1, name: 'A' }, { userId: 7, tempId: -70 }), storage);
  queueTaskPatch(5, { name: 'other' }, storage);
  let calls = 0;
  await assert.rejects(
    replayQueuedOperations(
      { request: async () => (++calls === 1 ? { id: 700 } : Promise.reject(new Error('offline'))) },
      storage
    ),
    /offline/
  );
  queueTaskPatch(-70, { name: 'A2' }, storage); // the UI still shows the temp id
  const sent = [];
  await replayQueuedOperations({ request: async (m, path, body) => (sent.push([m, path, body]), {}) }, storage);
  assert.deepEqual(sent, [
    ['PATCH', '/tasks/5', { name: 'other' }],
    ['PATCH', '/tasks/700', { name: 'A2' }]
  ]);
});

test('deleting an unsynced parent keeps an unsynced child that was moved out of it', async () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'A' }, { userId: 7, tempId: -80 }), storage);
  queueProjectCreate(createOfflineProject({ name: 'B', parent_id: -80 }, { userId: 7, tempId: -81 }), storage);
  queueProjectCreate(createOfflineProject({ name: 'C' }, { userId: 7, tempId: -82 }), storage);
  queueProjectPatch(-81, { parent_id: -82 }, storage);
  queueProjectDelete(-80, storage);
  const sent = [];
  let next = 1;
  await replayQueuedOperations(
    { request: async (m, path, body) => (sent.push([m, path, body]), { id: next++ }) },
    storage
  );
  assert.deepEqual(sent.map(([m, path]) => `${m} ${path}`), [
    'POST /projects',
    'POST /projects',
    'POST /projects',
    'PATCH /projects/2',
    'DELETE /projects/1'
  ]);
});

test('discarding an unsynced project keeps a subtask whose parent was moved out', async () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'Temp' }, { userId: 7, tempId: -90 }), storage);
  queueTaskCreate(createOfflineTask({ project_id: -90, name: 'Parent' }, { userId: 7, tempId: -91 }), storage);
  queueTaskCreate(createOfflineTask({ project_id: -90, parent_id: -91, name: 'Child' }, { userId: 7, tempId: -92 }), storage);
  queueTaskPatch(-91, { project_id: 3 }, storage); // folds into the parent's create
  queueProjectDelete(-90, storage);
  assert.deepEqual(
    queued(storage).map((op) => op.body?.name),
    ['Parent', 'Child']
  );
});

test('a replay still running when the user signs out stops writing to the queue', async () => {
  const storage = createMemoryStorage();
  queueTaskCreate(createOfflineTask({ project_id: 1, name: 'Mine' }, { userId: 7, tempId: -1 }), storage);
  await replayQueuedOperations(
    {
      request: async () => {
        clearOfflineState(storage); // signed out while the POST was in flight
        queueTaskCreate(createOfflineTask({ project_id: 2, name: 'Next user' }, { userId: 8, tempId: -1 }), storage);
        return { id: 50 };
      }
    },
    storage
  );
  assert.deepEqual(queued(storage).map((op) => [op.tempId, op.body.name]), [[-1, 'Next user']]);
  assert.equal(storage.getItem('toodue.offline.idMap.v1'), null);
});

test('offline project moves replay in order instead of folding into creates', async () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'A' }, { userId: 7, tempId: -1 }), storage);
  queueProjectCreate(createOfflineProject({ name: 'B' }, { userId: 7, tempId: -2 }), storage);
  queueProjectPatch(-1, { parent_id: -2 }, storage);
  queueProjectPatch(-1, { parent_id: null }, storage);
  queueProjectPatch(-2, { parent_id: -1 }, storage);
  const sent = [];
  let next = 10;
  await replayQueuedOperations(
    { request: async (m, path, body) => (sent.push(`${m} ${path} ${JSON.stringify(body)}`), { id: next++ }) },
    storage
  );
  assert.deepEqual(sent, [
    'POST /projects {"name":"A","color":"slate"}',
    'POST /projects {"name":"B","color":"slate"}',
    'PATCH /projects/10 {"parent_id":11}',
    'PATCH /projects/10 {"parent_id":null}',
    'PATCH /projects/11 {"parent_id":10}'
  ]);
});

test('a create whose server id was saved before its acknowledgement is not sent again', async () => {
  const storage = createMemoryStorage();
  queueTaskCreate(createOfflineTask({ project_id: 1, name: 'Once' }, { userId: 7, tempId: -5 }), storage);
  queueTaskPatch(-5, { name: 'Once' }, storage);
  storage.setItem('toodue.offline.idMap.v1', JSON.stringify([[-5, 55]])); // stopped mid-acknowledgement
  const sent = [];
  await replayQueuedOperations({ request: async (m, path) => (sent.push(`${m} ${path}`), {}) }, storage);
  assert.deepEqual(sent, []);
});

test('completing an unsynced parent keeps its subtasks and completes it after creating them', () => {
  const storage = createMemoryStorage();
  queueTaskCreate(createOfflineTask({ project_id: 1, name: 'Parent' }, { userId: 7, tempId: -1 }), storage);
  queueTaskCreate(createOfflineTask({ project_id: 1, parent_id: -1, name: 'Sub' }, { userId: 7, tempId: -2 }), storage);
  queueTaskPatch(-1, { completed: true, completed_on: '2026-12-14' }, storage);
  assert.deepEqual(queued(storage).map((op) => op.type), ['task.create', 'task.create', 'task.patch']);
});

test('an offline reorder replays as one reorder request with resolved ids', async () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'New' }, { userId: 7, tempId: -3 }), storage);
  queueProjectReorder(
    [
      { id: 5, parent_id: null, sort_order: 0, name: 'ignored' },
      { id: -3, parent_id: 5, sort_order: 1 }
    ],
    storage
  );
  const sent = [];
  await replayQueuedOperations(
    { request: async (m, path, body) => (sent.push([m, path, body]), m === 'POST' && path === '/projects' ? { id: 9 } : {}) },
    storage
  );
  assert.deepEqual(sent.at(-1), [
    'POST',
    '/projects/reorder',
    { items: [{ id: 5, parent_id: null, sort_order: 0 }, { id: 9, parent_id: 5, sort_order: 1 }] }
  ]);
});

test('a reorder queued as PATCHes by an older version replays as reorders', async () => {
  const storage = createMemoryStorage();
  storage.setItem(
    'toodue.offline.queue.v1',
    JSON.stringify([{ type: 'project.patch', id: 4, body: { id: 4, parent_id: 2, sort_order: 3 } }])
  );
  const sent = [];
  await replayQueuedOperations({ request: async (m, path, body) => (sent.push([m, path, body]), {}) }, storage);
  assert.deepEqual(sent, [['POST', '/projects/reorder', { items: [{ id: 4, parent_id: 2, sort_order: 3 }] }]]);
});

test('a large offline reorder is sent in batches the server accepts', async () => {
  const storage = createMemoryStorage();
  const items = Array.from({ length: 1201 }, (_, i) => ({ id: i + 1, parent_id: null, sort_order: i }));
  queueProjectReorder(items, storage);
  const sizes = [];
  await replayQueuedOperations({ request: async (m, path, body) => (sizes.push(body.items.length), {}) }, storage);
  assert.deepEqual(sizes, [500, 500, 201]);
});

test('a large reorder interrupted mid-way resumes after the last accepted batch', async () => {
  const storage = createMemoryStorage();
  const items = Array.from({ length: 1100 }, (_, i) => ({ id: i + 1, parent_id: null, sort_order: i }));
  queueProjectReorder(items, storage);
  let calls = 0;
  await assert.rejects(
    replayQueuedOperations(
      { request: async () => (++calls === 2 ? Promise.reject(new Error('offline')) : {}) },
      storage
    ),
    /offline/
  );
  const firsts = [];
  await replayQueuedOperations({ request: async (m, path, body) => (firsts.push(body.items[0].id), {}) }, storage);
  assert.deepEqual(firsts, [501, 1001]);
});

test('reordering an unsynced project among its siblings still lets deleting it discard everything', () => {
  const storage = createMemoryStorage();
  queueProjectCreate(createOfflineProject({ name: 'Temp' }, { userId: 7, tempId: -60 }), storage);
  queueProjectReorder([{ id: 5, parent_id: null, sort_order: 0 }, { id: -60, parent_id: null, sort_order: 1 }], storage);
  queueProjectDelete(-60, storage);
  assert.deepEqual(queued(storage), [{ type: 'project.reorder', items: [{ id: 5, parent_id: null, sort_order: 0 }] }]);
});

test('a reorder the server rejects as stale is skipped so later work still syncs', async () => {
  const storage = createMemoryStorage();
  queueProjectReorder([{ id: 1, parent_id: null, sort_order: 0 }], storage);
  queueTaskPatch(8, { name: 'after' }, storage);
  const sent = [];
  await replayQueuedOperations(
    {
      request: async (m, path, body) => {
        sent.push(`${m} ${path}`);
        if (path === '/projects/reorder') throw Object.assign(new Error('forbidden'), { status: 403 });
        return {};
      }
    },
    storage
  );
  assert.deepEqual(sent, ['POST /projects/reorder', 'PATCH /tasks/8']);
  assert.deepEqual(queued(storage), []);
});

test('an offline-created item can be looked up by its temporary id after it syncs', async () => {
  const storage = createMemoryStorage();
  queueTaskCreate(createOfflineTask({ project_id: 1, name: 'Later' }, { userId: 7, tempId: -77 }), storage);
  await replayQueuedOperations({ request: async () => ({ id: 770 }) }, storage);
  assert.equal(offlineServerId(-77, storage), 770);
  assert.equal(offlineServerId(-78, storage), undefined);
  assert.equal(offlineServerId(5, storage), undefined);
});

test('a malformed stored id map is ignored rather than breaking edits or replay', async () => {
  for (const bad of ['{}', '[1]', '[[1,"x"]]', 'null']) {
    const storage = createMemoryStorage();
    storage.setItem('toodue.offline.idMap.v1', bad);
    assert.equal(offlineServerId(-1, storage), undefined);
    queueTaskPatch(4, { name: 'x' }, storage);
    await replayQueuedOperations({ request: async () => ({}) }, storage);
  }
});
