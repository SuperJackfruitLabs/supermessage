<script lang="ts">
  // "Sign in again", across the top of the app, when the homeserver refused
  // this OAuth session (`reauth.ts`). iOS's and Android's `ReauthBanner`.
  //
  // Not a sign-out: the rooms and messages stay on screen under it, and
  // signing in again goes back through the homeserver's own page in the
  // system browser, as the first sign-in did. Signing out instead is offered
  // beside it, after a confirmation, for someone who would rather not.

  import { reauthMessage, type ReauthPrompt } from "$lib/reauth";

  export interface Props {
    prompt: ReauthPrompt;
    busy: boolean;
    onSignInAgain: () => void;
    onSignOut: () => void;
  }

  let { prompt, busy, onSignInAgain, onSignOut }: Props = $props();
  let confirmsSignOut = $state(false);
</script>

<section
  class="m-3 mb-0 flex flex-col gap-2 rounded-card border border-border bg-surface-raised p-4"
  aria-labelledby="reauth-title"
  data-testid="reauth-banner"
>
  <h2 id="reauth-title" class="text-ui-lg font-medium text-content">Sign in again</h2>
  <p class="text-ui text-content-muted">{reauthMessage(prompt)}</p>
  {#if prompt.problem}
    <p role="alert" class="text-meta text-danger">{prompt.problem}</p>
  {/if}
  <div class="flex flex-wrap gap-2">
    {#if confirmsSignOut}
      <span class="self-center text-ui text-content">Sign out of this device? Messages and keys on it are removed.</span>
      <button
        type="button"
        class="rounded-control px-3 py-2 text-ui text-danger transition-colors hover:bg-surface-sunken"
        onclick={() => {
          confirmsSignOut = false;
          onSignOut();
        }}>Sign out</button
      >
      <button
        type="button"
        class="rounded-control px-3 py-2 text-ui text-content transition-colors hover:bg-surface-sunken"
        onclick={() => (confirmsSignOut = false)}>Cancel</button
      >
    {:else}
      <button
        type="button"
        class="rounded-control bg-accent px-4 py-2 text-sm font-medium text-accent-content transition-opacity disabled:opacity-60"
        disabled={busy}
        onclick={onSignInAgain}
        data-testid="reauth-sign-in">{busy ? "Waiting for the browser…" : "Sign in again"}</button
      >
      <button
        type="button"
        class="rounded-control border border-border px-3 py-2 text-ui text-content transition-colors hover:bg-surface-sunken disabled:opacity-60"
        disabled={busy}
        onclick={() => (confirmsSignOut = true)}>Sign out</button
      >
    {/if}
  </div>
</section>
