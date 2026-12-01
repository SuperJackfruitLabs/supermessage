<script lang="ts">
  import type { GateCheck } from "$lib/ipc";

  /**
   * What is drawn under a machine check's line (`core::gate_checks`): what the board said about a
   * failed one, then a link to its result — on a pending card's checks and on the receipt of a card
   * a failed check sent back. iOS and Android draw the same things in the same order.
   *
   * `detail` is the sender's text: plain interpolation only. `url` passed the core's `safe_url`
   * (`https://`, printable ASCII) before it got here, and it is handed to the container to open —
   * this component reaches no Tauri plugin. The address is drawn in full under the link, so a
   * reader sees where it goes before following it. Without an opener the link is not drawn at all.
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
    class="mt-0.5 block rounded-control text-left font-sans text-meta text-content-muted transition-colors hover:text-content"
    data-testid="check-link"
    onclick={() => onOpenLink?.(url)}
  >
    <span class="underline underline-offset-2">Open the result ↗</span>
    <span class="block font-mono break-all text-content-muted" data-testid="check-link-url">{url}</span>
  </button>
{/if}
