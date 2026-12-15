<script>
  import { dialog } from '../dialog.js';
  import { ui } from '../state.svelte.js';
  import { SHORTCUT_GROUPS } from '../shortcuts.js';
  import { X } from '@lucide/svelte';

  function close() {
    ui.showShortcuts = false;
  }

  function onkeydown(e) {
    if (e.key === 'Escape') close();
  }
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
    aria-labelledby="shortcuts-title"
    class="max-h-[92dvh] w-full overflow-y-auto rounded-t-2xl bg-white p-5 shadow-xl sm:max-w-md sm:rounded-2xl dark:bg-zinc-900"
    style="padding-bottom: max(1.25rem, env(safe-area-inset-bottom))"
  >
    <div class="flex items-center justify-between">
      <h2 id="shortcuts-title" class="text-lg font-semibold">Keyboard shortcuts</h2>
      <button aria-label="Close" onclick={close} class="p-1 text-zinc-400 hover:text-zinc-600">
        <X size={18} />
      </button>
    </div>
    {#each SHORTCUT_GROUPS as group}
      <h3 class="mt-5 mb-1 text-xs font-semibold tracking-wide text-zinc-500 uppercase">{group.title}</h3>
      <dl class="divide-y divide-zinc-100 dark:divide-zinc-800">
        {#each group.items as item}
          <div class="flex items-center justify-between gap-4 py-2 text-sm">
            <dt class="text-zinc-700 dark:text-zinc-300">{item.label}</dt>
            <dd class="flex flex-none items-center gap-1 text-xs text-zinc-400">
              {#each item.keys as key, i}
                {#if i > 0}<span>{item.then ? 'then' : '+'}</span>{/if}
                <kbd class="kbd">{key}</kbd>
              {/each}
            </dd>
          </div>
        {/each}
      </dl>
    {/each}
  </div>
</div>
