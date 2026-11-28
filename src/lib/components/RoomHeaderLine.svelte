<script lang="ts">
  import type { RoomStatus } from "$lib/ipc";
  import StatusPill from "./StatusPill.svelte";
  import { memberCountLabel } from "./roomHeaderView";

  /**
   * The header's second line under the room's name (iOS `RoomScreen.swift:194-220`):
   * the status pill for an agent's room, else "N members" for a room of people.
   * Nothing at all when it has neither — the line does not hold a blank row open.
   */
  export interface Props {
    status: RoomStatus | null;
    word: string | null;
    members: number | null;
    /**
     * "Not encrypted" for a room known to be in the clear (`notEncryptedLabel`), else `null`.
     * Drawn beside the line above, never instead of it, and for as long as it is true.
     */
    notEncrypted?: string | null;
  }

  let { status, word, members, notEncrypted = null }: Props = $props();
  const count = $derived(memberCountLabel(members));
</script>

{#snippet line()}
  {#if status !== null && word !== null}
    <div class="flex min-w-0"><StatusPill {status} {word} /></div>
  {:else if count !== null}
    <p class="truncate text-meta text-content-muted" data-testid="member-count">{count}</p>
  {/if}
{/snippet}

{#if notEncrypted !== null}
  <div class="flex min-w-0 items-center gap-2">
    {@render line()}
    <p class="shrink-0 text-meta text-content-muted" data-testid="not-encrypted">{notEncrypted}</p>
  </div>
{:else}
  {@render line()}
{/if}
