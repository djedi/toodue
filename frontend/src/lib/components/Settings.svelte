<script>
  import { dialog } from '../dialog.js';
  import { api } from '../api.js';
  import { apiKeyCreatedMessage, maskApiKey } from '../apiKeys.js';
  import { summarizeScope } from '../oauth.js';
  import { API_BASE, apiUrl, isTauri, openApiLink } from '../native.js';
  import { data, ui, refresh, refreshTasks, signOut, deleteAccount, listBlockedUsers, unblockUser, toast, markTasksDeleted, mutationSession, sessionValid } from '../state.svelte.js';
  import { purgeMessage } from '../completed.js';
  import ThemeSwitcher from './ThemeSwitcher.svelte';
  import ColorSchemePicker from './ColorSchemePicker.svelte';
  import { DISPLAY_SIZES, readDisplaySize, saveDisplaySize } from '../displaySize.js';

  let displaySize = $state(readDisplaySize());
  import {
    X,
    BookOpen,
    Bot,
    CalendarPlus,
    CalendarSync,
    Copy,
    FileUp,
    ChevronRight,
    KeyRound,
    LogOut,
    Trash2,
    Eraser,
    Unplug,
    UserX,
    LifeBuoy
  } from '@lucide/svelte';

  let importInput = $state(null);
  let importing = $state(false);
  let google = $state(null); // { configured, connected }
  let apiKeys = $state([]);
  let apiKeyName = $state('');
  let newApiKey = $state(null);
  let apiKeyBusy = $state(false);
  let mcpUrl = $state('');
  let connections = $state([]);
  let purging = $state(false);
  let blocked = $state([]);

  // Only the latest status read applies, so a slow one can't undo a disconnect.
  let googleStatusSeq = 0;
  const loadGoogleStatus = () => {
    const seq = ++googleStatusSeq;
    return api
      .get('/google/status')
      .then((g) => seq === googleStatusSeq && (google = g))
      .catch(() => {});
  };

  // Native apps connect Google in the system browser, so re-check on return.
  $effect(() => {
    const onVisible = () => document.visibilityState === 'visible' && loadGoogleStatus();
    document.addEventListener('visibilitychange', onVisible);
    // The macOS app's window stays visible beside the browser, so it re-checks on
    // focus, a few times in case the browser is still finishing the connection.
    // One polling run at a time; a new focus or closing Settings cancels the old one.
    let run = 0;
    let retry;
    const onFocus = () => {
      clearTimeout(retry);
      const mine = ++run;
      let tries = 0;
      const check = () =>
        loadGoogleStatus().then(() => {
          if (mine !== run) return;
          if (google?.configured && !google.connected && ++tries < 8) retry = setTimeout(check, 2000);
        });
      check();
    };
    if (isTauri) window.addEventListener('focus', onFocus);
    return () => {
      run++;
      clearTimeout(retry);
      document.removeEventListener('visibilitychange', onVisible);
      if (isTauri) window.removeEventListener('focus', onFocus);
    };
  });

  $effect(() => {
    loadGoogleStatus();
    api.get('/api-keys').then((keys) => (apiKeys = keys)).catch(() => {});
    api.get('/mcp/info').then((r) => (mcpUrl = r.mcp_url)).catch(() => {});
    api.get('/oauth/connections').then((c) => (connections = c)).catch(() => {});
    listBlockedUsers().then((b) => (blocked = b)).catch(() => {});
  });

  async function unblock(person) {
    try {
      await unblockUser(person.id);
      blocked = blocked.filter((b) => b.id !== person.id);
      toast(`Unblocked ${person.name}`);
    } catch (err) {
      toast(err.message);
    }
  }

  async function copyMcpUrl() {
    if (!mcpUrl) return;
    await navigator.clipboard.writeText(mcpUrl).catch(() => {});
    toast('MCP server URL copied. Add it to your agent as a remote MCP server');
  }

  async function disconnectAgent(c) {
    if (!confirm(`Disconnect ${c.client_name}? It will lose access to your TooDue account immediately.`))
      return;
    try {
      await api.del(`/oauth/connections/${c.id}`);
      connections = connections.filter((x) => x.id !== c.id);
      toast(`${c.client_name} disconnected`);
    } catch (err) {
      toast(err.message);
    }
  }

  async function createApiKey(e) {
    e.preventDefault();
    const name = apiKeyName.trim();
    if (!name || apiKeyBusy) return;
    apiKeyBusy = true;
    try {
      const created = await api.post('/api-keys', { name });
      apiKeys = [created.api_key, ...apiKeys];
      newApiKey = created.key;
      apiKeyName = '';
      await navigator.clipboard.writeText(created.key).catch(() => {});
      toast(apiKeyCreatedMessage(name));
    } catch (err) {
      toast(err.message);
    } finally {
      apiKeyBusy = false;
    }
  }

  async function revokeApiKey(id) {
    if (!confirm('Revoke this API key? Apps using it will stop working immediately.')) return;
    try {
      await api.del(`/api-keys/${id}`);
      apiKeys = apiKeys.filter((k) => k.id !== id);
      toast('API key revoked');
    } catch (err) {
      toast(err.message);
    }
  }

  async function copyNewApiKey() {
    if (!newApiKey) return;
    try {
      await navigator.clipboard.writeText(newApiKey);
      toast('API key copied');
    } catch {
      toast('Could not copy to clipboard — copy the key manually');
    }
  }

  async function disconnectGoogle() {
    if (!confirm('Disconnect Google Calendar? The TooDue calendar will be removed from your Google account.'))
      return;
    try {
      await api.post('/google/disconnect');
      googleStatusSeq++;
      google = { ...google, connected: false };
      toast('Google Calendar disconnected');
    } catch (err) {
      toast(err.message);
    }
  }

  async function purgeAllCompleted() {
    if (purging) return;
    if (
      !confirm(
        'Permanently delete every completed task in all of your projects, including shared ones? Their subtasks go too. This cannot be undone.'
      )
    )
      return;
    purging = true;
    const session = mutationSession();
    try {
      const r = await api.del('/tasks/completed');
      if (!sessionValid(session)) return;
      markTasksDeleted(r.ids ?? []);
      toast(purgeMessage(r));
      await refreshTasks().catch(() => {});
    } catch (err) {
      if (sessionValid(session)) toast(err.message);
    } finally {
      purging = false;
    }
  }

  function close() {
    ui.showSettings = false;
  }

  function onkeydown(e) {
    if (e.key === 'Escape') close();
  }

  async function importTaskBackup(e) {
    const file = e.target.files?.[0];
    if (!file) return;
    importing = true;
    const form = new FormData();
    form.append('file', file);
    try {
      const r = await api.post('/import/backup', form);
      await refresh();
      let msg = `Imported ${r.tasks} tasks across ${r.projects} projects`;
      if (r.comments) msg += `, ${r.comments} comments`;
      if (r.recurring_converted) {
        msg += ` (${r.recurring_converted} recurring dates became one-time)`;
      }
      toast(msg);
    } catch (err) {
      toast(err.message);
    } finally {
      importing = false;
      e.target.value = '';
    }
  }

  async function copyCalendarUrl() {
    try {
      const { url } = await api.get('/me/calendar');
      const absolute = (API_BASE || location.origin) + url;
      await navigator.clipboard.writeText(absolute);
      toast('Calendar feed URL copied — subscribe to it in Google Calendar or Fantastical');
    } catch (err) {
      toast(err.message);
    }
  }

  let deleting = $state(false);
  let deletePassword = $state('');
  let deleteBusy = $state(false);

  async function confirmDeleteAccount(e) {
    e.preventDefault();
    if (!deletePassword || deleteBusy) return;
    deleteBusy = true;
    try {
      await deleteAccount(deletePassword);
      toast('Your account and all of its data have been deleted');
    } catch (err) {
      toast(err.message);
    } finally {
      deleteBusy = false;
    }
  }

  const row =
    'flex w-full items-center gap-3 rounded-xl border border-zinc-200 px-4 py-3 text-left dark:border-zinc-800';
</script>

<svelte:window {onkeydown} />

<div
  class="fixed inset-0 z-40 flex items-end justify-center bg-black/40 sm:items-center sm:p-6"
  role="presentation"
  onclick={(e) => e.target === e.currentTarget && close()}
>
  <div
    role="dialog"
    use:dialog
    aria-modal="true"
    aria-labelledby="settings-title"
    class="max-h-[92dvh] w-full overflow-y-auto rounded-t-2xl bg-white p-5 shadow-xl sm:max-w-md sm:rounded-2xl dark:bg-zinc-900"
    style="padding-bottom: max(1.25rem, env(safe-area-inset-bottom))"
  >
    <div class="flex items-center justify-between">
      <h2 id="settings-title" class="text-lg font-semibold">Settings</h2>
      <button aria-label="Close" onclick={close} class="p-1 text-zinc-400 hover:text-zinc-600">
        <X size={18} />
      </button>
    </div>

    <div class="mt-3 flex items-center gap-3">
      <div
        class="flex h-10 w-10 flex-none items-center justify-center rounded-full bg-brand-100 text-base font-bold text-brand-700 dark:bg-brand-950 dark:text-brand-300"
      >
        {data.user.name.slice(0, 1).toUpperCase()}
      </div>
      <div class="min-w-0">
        <p class="truncate text-sm font-semibold">{data.user.name}</p>
        <p class="truncate text-xs text-zinc-400">{data.user.email}</p>
      </div>
    </div>

    <div class="mt-4 space-y-3">
      <div class="{row} justify-between">
        <span class="text-sm font-medium">Theme</span>
        <ThemeSwitcher />
      </div>

      <div class="{row} flex-col items-stretch gap-2">
        <div>
          <span class="block text-sm font-medium">Color scheme</span>
          <span class="block text-xs text-zinc-400">Pick the main accent color for buttons, links, and highlights</span>
        </div>
        <ColorSchemePicker />
      </div>

      <fieldset class="min-w-0 rounded-xl border border-zinc-200 px-4 py-3 dark:border-zinc-800">
        <legend class="px-1 text-sm font-medium">Mobile display size</legend>
        <p id="display-size-help" class="text-xs text-zinc-500 dark:text-zinc-400">Text and spacing on this device only. Applies to mobile web and the iPhone, iPad and Android apps; desktop and the Mac app stay standard.</p>
        <div class="mt-3 flex flex-wrap gap-2" aria-describedby="display-size-help">
          {#each DISPLAY_SIZES as size}
            <label class="flex min-h-11 cursor-pointer items-center gap-2 rounded-lg border border-zinc-200 px-3 py-2 text-sm has-checked:border-brand-600 has-checked:bg-brand-50 dark:border-zinc-700 dark:has-checked:bg-brand-950">
              <input
                id={'display-size-' + size.value}
                type="radio"
                name="display-size"
                value={size.value}
                checked={displaySize === size.value}
                onchange={() => (displaySize = saveDisplaySize(size.value))}
                class="accent-brand-600"
              />
              {size.label}
            </label>
          {/each}
        </div>
        <div class="display-size-preview mt-3 rounded-lg bg-zinc-50 p-3 dark:bg-zinc-800" style:--preview-scale={DISPLAY_SIZES.find((size) => size.value === displaySize).scale}>
          <p class="font-semibold">Plan a calmer day</p>
          <p class="mt-1 leading-relaxed">Your tasks, notes, and reminders stay easy to read.</p>
        </div>
      </fieldset>

      {#if google?.configured}
        {#if google.connected}
          <div class={row}>
            <CalendarSync size={18} class="text-emerald-600" />
            <span class="flex-1">
              <span class="block text-sm font-medium">Google Calendar connected</span>
              <span class="block text-xs text-zinc-400">
                Dated tasks sync both ways with your "TooDue" calendar
              </span>
            </span>
            <button onclick={disconnectGoogle} class="text-xs font-medium text-red-600 hover:underline dark:text-red-400">
              Disconnect
            </button>
          </div>
        {:else}
          <a href={apiUrl('/google/connect')} onclick={(e) => openApiLink(e, '/google/connect', api.post).catch((err) => toast(err.message))} class={row}>
            <CalendarSync size={18} class="text-zinc-400" />
            <span class="flex-1">
              <span class="block text-sm font-medium">Connect Google Calendar</span>
              <span class="block text-xs text-zinc-400">
                Two-way sync — move an event in Google and the task's date follows
              </span>
            </span>
            <ChevronRight size={15} class="text-zinc-400" />
          </a>
        {/if}
      {/if}

      <button onclick={copyCalendarUrl} class={row}>
        <CalendarPlus size={18} class="text-zinc-400" />
        <span class="flex-1">
          <span class="block text-sm font-medium">Calendar feed (read-only)</span>
          <span class="block text-xs text-zinc-400">
            Copy an iCal URL for Fantastical or other calendar apps
          </span>
        </span>
        <Copy size={15} class="text-zinc-400" />
      </button>

      <button
        onclick={() => importInput.click()}
        disabled={importing}
        class="{row} disabled:opacity-50"
      >
        <FileUp size={18} class="text-zinc-400" />
        <span class="flex-1">
          <span class="block text-sm font-medium">
            {importing ? 'Importing…' : 'Import task backup'}
          </span>
          <span class="block text-xs text-zinc-400">
            Upload a compatible task backup (.zip) to bring in your projects and tasks
          </span>
        </span>
        <ChevronRight size={15} class="text-zinc-400" />
      </button>
      <input
        bind:this={importInput}
        type="file"
        accept=".zip"
        class="hidden"
        onchange={importTaskBackup}
      />

      <div class="rounded-xl border border-zinc-200 px-4 py-3 dark:border-zinc-800">
        <div class="flex items-start gap-3">
          <Bot size={18} class="mt-0.5 flex-none text-zinc-400" />
          <div class="min-w-0 flex-1">
            <span class="block text-sm font-medium">AI agents</span>
            <span class="block text-xs text-zinc-400">
              Connect Claude, ChatGPT, Cursor, or any MCP client to manage your tasks. Add this URL as a
              remote MCP server and approve access in your browser.
            </span>
          </div>
        </div>

        <div class="mt-3 flex gap-2">
          <input
            readonly
            value={mcpUrl}
            aria-label="MCP server URL"
            onfocus={(e) => e.currentTarget.select()}
            class="min-w-0 flex-1 rounded-lg border border-zinc-200 bg-zinc-50 px-3 py-2 font-mono text-xs outline-none dark:border-zinc-700 dark:bg-zinc-800/60"
          />
          <button
            type="button"
            onclick={copyMcpUrl}
            disabled={!mcpUrl}
            class="flex items-center gap-1.5 rounded-lg bg-brand-600 px-3 py-2 text-sm font-semibold text-white disabled:opacity-40"
          >
            <Copy size={14} /> Copy
          </button>
        </div>
        <a
          href="https://docs.toodue.com/mcp.html"
          target="_blank"
          rel="noopener noreferrer"
          class="mt-2 inline-flex items-center gap-1.5 text-xs font-medium text-brand-600 hover:underline"
        >
          <BookOpen size={13} /> Setup guide for Claude, ChatGPT, Cursor, VS Code & more
        </a>

        {#if connections.length}
          <p class="mt-3 text-xs font-medium tracking-wide text-zinc-400 uppercase">Connected</p>
          <ul class="mt-1 space-y-1">
            {#each connections as c (c.id)}
              <li class="flex items-center gap-2 rounded-lg py-1.5">
                <div class="min-w-0 flex-1">
                  <div class="truncate text-sm font-medium">{c.client_name}</div>
                  <div class="truncate text-xs text-zinc-400">
                    {summarizeScope(c.scope)} · connected {c.created_at.slice(0, 10)}{c.last_used_at
                      ? ` · used ${c.last_used_at.slice(0, 10)}`
                      : ''}
                  </div>
                </div>
                <button
                  type="button"
                  aria-label="Disconnect {c.client_name}"
                  title="Disconnect"
                  onclick={() => disconnectAgent(c)}
                  class="p-1 text-zinc-400 hover:text-red-600"
                >
                  <Unplug size={15} />
                </button>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="mt-3 text-xs text-zinc-400">No agents connected yet.</p>
        {/if}
      </div>

      <div class="rounded-xl border border-zinc-200 px-4 py-3 dark:border-zinc-800">
        <div class="flex items-start gap-3">
          <KeyRound size={18} class="mt-0.5 flex-none text-zinc-400" />
          <div class="min-w-0 flex-1">
            <span class="block text-sm font-medium">API keys</span>
            <span class="block text-xs text-zinc-400">For scripts, the REST API, and agents that can't sign in with OAuth</span>
          </div>
        </div>

        {#if newApiKey}
          <div class="mt-3 rounded-lg border border-brand-200 bg-brand-50 p-2 text-xs text-brand-950 dark:border-brand-950 dark:bg-brand-950/60 dark:text-brand-100">
            <div class="font-semibold">Copy this key now. It will only be shown once.</div>
            <button type="button" onclick={copyNewApiKey} class="mt-1 w-full truncate rounded bg-white/70 px-2 py-1 text-left font-mono dark:bg-zinc-900/60">
              {newApiKey}
            </button>
          </div>
        {/if}

        <form onsubmit={createApiKey} class="mt-3 flex gap-2">
          <input
            bind:value={apiKeyName}
            placeholder="Key name, e.g. Claude Desktop"
            class="min-w-0 flex-1 rounded-lg border border-zinc-200 bg-transparent px-3 py-2 text-sm outline-none focus:border-brand-500 dark:border-zinc-700"
          />
          <button
            type="submit"
            disabled={!apiKeyName.trim() || apiKeyBusy}
            class="rounded-lg bg-brand-600 px-3 py-2 text-sm font-semibold text-white disabled:opacity-40"
          >
            Create
          </button>
        </form>

        {#if apiKeys.length}
          <ul class="mt-3 space-y-1">
            {#each apiKeys as key (key.id)}
              <li class="flex items-center gap-2 rounded-lg py-1.5">
                <div class="min-w-0 flex-1">
                  <div class="truncate text-sm font-medium">{key.name}</div>
                  <div class="truncate font-mono text-xs text-zinc-400">
                    {maskApiKey(key.prefix)} · created {key.created_at.slice(0, 10)}{key.last_used_at ? ` · used ${key.last_used_at.slice(0, 10)}` : ''}
                  </div>
                </div>
                <button type="button" aria-label="Revoke API key" onclick={() => revokeApiKey(key.id)} class="p-1 text-zinc-400 hover:text-red-600">
                  <Trash2 size={15} />
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>

      <div class="rounded-xl border border-zinc-200 px-4 py-3 dark:border-zinc-800">
        <div class="flex items-start gap-3">
          <UserX size={18} class="mt-0.5 flex-none text-zinc-400" />
          <div class="min-w-0 flex-1">
            <span class="block text-sm font-medium">Blocked people</span>
            <span class="block text-xs text-zinc-400">
              Block someone from a comment or a project's member list. They can't share projects with you and you won't see their comments.
            </span>
          </div>
        </div>
        {#if blocked.length}
          <ul class="mt-2 space-y-1">
            {#each blocked as person (person.id)}
              <li class="flex items-center gap-2 py-1">
                <div class="min-w-0 flex-1">
                  <div class="truncate text-sm font-medium">{person.name}</div>
                  <div class="truncate text-xs text-zinc-400">{person.email}</div>
                </div>
                <button type="button" onclick={() => unblock(person)} class="text-xs font-medium text-brand-600 hover:underline">
                  Unblock
                </button>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="mt-2 text-xs text-zinc-400">You haven't blocked anyone.</p>
        {/if}
      </div>

      <div class="flex items-center gap-3 rounded-xl border border-zinc-200 px-4 py-3 text-sm dark:border-zinc-800">
        <LifeBuoy size={18} class="flex-none text-zinc-400" />
        <span class="flex flex-1 flex-wrap gap-x-4 gap-y-1">
          <a href="https://toodue.com/support" target="_blank" rel="noopener noreferrer" class="font-medium text-brand-600 hover:underline">Help &amp; support</a>
          <a href="https://toodue.com/terms" target="_blank" rel="noopener noreferrer" class="text-zinc-500 hover:underline">Terms</a>
          <a href="https://toodue.com/privacy" target="_blank" rel="noopener noreferrer" class="text-zinc-500 hover:underline">Privacy</a>
        </span>
      </div>

      <button onclick={purgeAllCompleted} disabled={purging || data.offline} class="{row} disabled:opacity-50">
        <Eraser size={18} class="text-zinc-400" />
        <span class="flex-1">
          <span class="block text-sm font-medium">
            {purging ? 'Deleting…' : 'Delete all completed tasks'}
          </span>
          <span class="block text-xs text-zinc-400">
            Permanently remove completed tasks from every project. Each list also has its own "Delete completed".
          </span>
        </span>
        <ChevronRight size={15} class="text-zinc-400" />
      </button>

      <button
        onclick={signOut}
        class="{row} text-sm font-medium text-red-600 dark:text-red-400"
      >
        <LogOut size={18} /> Log out
      </button>

      {#if deleting}
        <form onsubmit={confirmDeleteAccount} class="rounded-xl border border-red-300 p-4 dark:border-red-900">
          <h3 class="text-sm font-semibold text-red-600 dark:text-red-400">Delete account</h3>
          <p class="mt-1 text-xs text-zinc-500">
            This permanently deletes your account, your projects, tasks, comments and attachments. Tasks you added to
            projects shared with you stay with their owners. This can't be undone.
          </p>
          <input
            type="password"
            bind:value={deletePassword}
            autocomplete="current-password"
            placeholder="Enter your password to confirm"
            class="mt-3 w-full rounded-lg border border-zinc-200 bg-transparent px-3 py-2 text-sm outline-none focus:border-red-500 dark:border-zinc-700"
          />
          <div class="mt-3 flex gap-2">
            <button type="button" onclick={() => ((deleting = false), (deletePassword = ''))} class="flex-1 rounded-lg border border-zinc-200 px-3 py-2 text-sm dark:border-zinc-700">
              Cancel
            </button>
            <button type="submit" disabled={!deletePassword || deleteBusy} class="flex-1 rounded-lg bg-red-600 px-3 py-2 text-sm font-semibold text-white disabled:opacity-40">
              {deleteBusy ? 'Deleting…' : 'Delete forever'}
            </button>
          </div>
        </form>
      {:else}
        <button onclick={() => (deleting = true)} class="{row} text-sm text-zinc-500">
          <Trash2 size={18} /> Delete account
        </button>
      {/if}
    </div>
  </div>
</div>
