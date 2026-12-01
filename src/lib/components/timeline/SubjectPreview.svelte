<script lang="ts">
  import type { GatePreviewBlock } from "$lib/ipc";

  /**
   * What a person must see before approving (`core::gate_v2::GatePreviewBlock`): a harness
   * permission.v2's tool, command, file changes and locations, and any link the agent attached.
   * iOS's `GatePreviewBlocks`, for the desktop.
   *
   * Every string is drawn verbatim, as plain-text interpolation: no markdown, no links found in
   * text, line breaks kept. A link block's `url` already passed the core's check (`https://`,
   * printable ASCII); it is shown in full, so the reader sees where it goes, and handed to
   * `onOpen` on a click — the container's system-browser opener, so this component reaches no
   * Tauri plugin itself (the first-run demo draws it too). It is a button, never an `href` fed
   * from the payload, as everywhere else on the dispatch card; without `onOpen` it is plain text.
   */
  export interface Props {
    blocks: GatePreviewBlock[];
    /** Opens a link in the system browser; absent, a link is drawn as text only. */
    onOpen?: (url: string) => void;
  }

  let { blocks, onOpen }: Props = $props();
</script>

<div class="flex flex-col gap-2 border-t border-border px-3 py-2" data-testid="decision-preview">
  {#each blocks as block, i (i)}
    {#if block.type === "text"}
      <div class="min-w-0">
        {#if block.label}
          <p class="m-0 font-sans text-label break-words text-content-muted">{block.label}</p>
        {/if}
        <pre
          class="selectable m-0 mt-0.5 max-h-80 overflow-auto rounded-control border border-border bg-surface-sunken px-2 py-1.5 font-mono text-meta break-words whitespace-pre-wrap text-content"
          data-testid="decision-preview-text">{block.text}</pre>
      </div>
    {:else if block.type === "field"}
      <p class="m-0 min-w-0 break-words" data-testid="decision-preview-field">
        <span class="font-sans text-label text-content-muted">{block.label}</span>
        <span class="selectable">{block.value}</span>
      </p>
    {:else if block.type === "link"}
      <p class="m-0 min-w-0 break-words" data-testid="decision-preview-link">
        <span class="font-sans text-label text-content-muted">{block.label}</span>
        {#if onOpen}
          <button
            type="button"
            class="min-w-0 max-w-full cursor-pointer text-left break-all text-accent underline underline-offset-2"
            onclick={() => onOpen(block.url)}
          >
            {block.url}
          </button>
        {:else}
          <span class="selectable break-all">{block.url}</span>
        {/if}
      </p>
    {/if}
  {/each}
</div>
