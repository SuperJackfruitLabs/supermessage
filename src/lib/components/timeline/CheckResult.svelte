<script lang="ts">
  import type { GateCheck } from "$lib/ipc";

  /**
   * What is drawn under a machine check's line (`core::gate_checks`): what the board said about a
   * failed one, and a link to its result — on a pending card's checks and on the receipt of a card
   * a failed check sent back. iOS and Android draw the same two things.
   *
   * `detail` is the sender's text: plain interpolation only. `url` passed the core's `safe_url`
   * (`https://`, printable ASCII) before it got here, and it is handed to the container to open —
   * this component reaches no Tauri plugin. Without an opener the link is not drawn at all.
   */
  let { check, onOpenLink }: { check: GateCheck; onOpenLink?: (url: string) => void } = $props();
</script>

{#if check.detail}
  <p class="selectable m-0 mt-0.5 font-sans text-meta break-words text-content-muted" data-testid="check-detail">
    {check.detail}
  </p>
{/if}
{#if check.url && onOpenLink}
  {@const url = check.url}
  <button
    type="button"
    class="mt-0.5 rounded-control font-sans text-meta text-content-muted underline underline-offset-2 transition-colors hover:text-content"
    title={url}
    data-testid="check-link"
    onclick={() => onOpenLink?.(url)}
  >
    Open the result ↗
  </button>
{/if}
