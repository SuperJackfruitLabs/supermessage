<script lang="ts">
  // First screen a user sees: homeserver, username and password, always.
  // When the homeserver advertises OAuth 2.0 sign-in (`login_options`, asked
  // whenever the address changes), a second button signs in through the
  // homeserver's own page in the system browser instead
  // (`commands_oauth.rs`). Nothing here names what is behind that page.
  //
  // Goes through `roomsStore.login`, never `ipc.ts` directly: the core
  // restarts its room-list sequence counter on every login, and only
  // `roomsStore`'s wrapper re-arms the webview's tracker to match. See
  // `rooms.svelte.ts`'s module doc comment for the full hazard.

  import { goto } from "$app/navigation";
  import { roomsStore } from "$lib/stores/rooms.svelte";
  import { markFreshSignIn } from "$lib/stores/freshSignIn";
  import { browserOnboarding } from "$lib/onboarding";
  import Welcome from "$lib/components/Welcome.svelte";
  import { loginOptions, oauthLoginAbort, type CoreError } from "$lib/ipc";
  import { loginMessage, oauthLoginMessage } from "./loginMessage";
  import { createLoginGate } from "./loginGate";

  // The welcome until it has been passed once on this install, then the form.
  const gate = createLoginGate({ onboarding: browserOnboarding(), markFreshSignIn });
  let view = $state<"welcome" | "form">(gate.view);

  let homeserver = $state("https://id.agentpod.dev");
  let username = $state("");
  let password = $state("");
  let submitting = $state(false);
  let errorMessage = $state<string | null>(null);

  const canSubmit = $derived(
    !submitting && homeserver.trim() !== "" && username.trim() !== "" && password !== "",
  );

  // Whether this homeserver offers OAuth sign-in, asked again (debounced)
  // whenever the address changes. A stale answer for an address that has
  // since changed is dropped.
  let offersOAuth = $state(false);
  let waitingForBrowser = $state(false);
  $effect(() => {
    const asked = homeserver.trim();
    offersOAuth = false;
    if (asked === "") return;
    const timer = setTimeout(() => {
      loginOptions(asked)
        .then((options) => {
          if (homeserver.trim() === asked) offersOAuth = options.oauth;
        })
        .catch(() => {
          // Password stays on offer; its own attempt reports what is wrong.
        });
    }, 400);
    return () => clearTimeout(timer);
  });

  async function handleOAuth(): Promise<void> {
    if (submitting || homeserver.trim() === "") return;
    submitting = true;
    waitingForBrowser = true;
    errorMessage = null;
    try {
      await roomsStore.oauthLogin(homeserver.trim());
      gate.signedIn();
      await goto("/");
    } catch (err) {
      errorMessage = oauthLoginMessage(err as CoreError);
    } finally {
      submitting = false;
      waitingForBrowser = false;
    }
  }

  function cancelOAuth(): void {
    void oauthLoginAbort();
  }

  async function handleSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (!canSubmit) return;

    submitting = true;
    errorMessage = null;
    try {
      await roomsStore.login(homeserver.trim(), username.trim(), password);
      // The main page sets recovery up once it mounts (`freshSignIn.ts`) and then, once any new
      // recovery key has been dealt with, offers the first-run demo.
      gate.signedIn();
      await goto("/");
    } catch (err) {
      errorMessage = loginMessage(err as CoreError);
    } finally {
      submitting = false;
    }
  }
</script>

{#if view === "welcome"}
  <Welcome
    onContinue={() => {
      gate.passWelcome();
      view = "form";
    }}
  />
{:else}
<main
  class="flex min-h-dvh flex-col items-center justify-center overflow-y-auto bg-surface-sunken p-6"
  style="padding-top: calc(1.5rem + var(--inset-top)); padding-bottom: calc(1.5rem + var(--inset-bottom));"
>
  <div class="w-full max-w-sm rounded-card border border-border bg-surface-raised p-8">
    <div class="mb-6 text-center">
      <h1 class="text-xl font-semibold tracking-tight">Sign in</h1>
      <p class="mt-1 text-sm text-content-muted">Connect to your Matrix homeserver</p>
    </div>

    <form class="flex flex-col gap-4" onsubmit={handleSubmit}>
      <div class="flex flex-col gap-1.5">
        <label for="homeserver" class="text-sm font-medium text-content">Homeserver</label>
        <input
          id="homeserver"
          type="text"
          autocomplete="url"
          bind:value={homeserver}
          disabled={submitting}
          class="rounded-control border border-border bg-surface px-3 py-2 text-sm text-content outline-none focus:border-accent disabled:opacity-60"
        />
      </div>

      <div class="flex flex-col gap-1.5">
        <label for="username" class="text-sm font-medium text-content">Username</label>
        <input
          id="username"
          type="text"
          autocomplete="username"
          bind:value={username}
          disabled={submitting}
          class="rounded-control border border-border bg-surface px-3 py-2 text-sm text-content outline-none focus:border-accent disabled:opacity-60"
        />
      </div>

      <div class="flex flex-col gap-1.5">
        <label for="password" class="text-sm font-medium text-content">Password</label>
        <input
          id="password"
          type="password"
          autocomplete="current-password"
          bind:value={password}
          disabled={submitting}
          class="rounded-control border border-border bg-surface px-3 py-2 text-sm text-content outline-none focus:border-accent disabled:opacity-60"
        />
      </div>

      <!--
        Fixed-height reserved slot so the error appearing/disappearing never
        shifts the button below it.
      -->
      <div class="min-h-10">
        {#if errorMessage}
          <p class="selectable text-sm text-danger" role="alert">{errorMessage}</p>
        {/if}
      </div>

      <button
        type="submit"
        disabled={!canSubmit}
        class="rounded-control bg-accent px-4 py-2 text-sm font-medium text-accent-content transition-opacity disabled:opacity-60"
      >
        {submitting && !waitingForBrowser ? "Signing in…" : "Sign in"}
      </button>

      {#if offersOAuth}
        {#if waitingForBrowser}
          <p class="text-center text-sm text-content-muted" role="status">
            Finish signing in in your browser.
            <button type="button" class="underline" onclick={cancelOAuth}>Cancel</button>
          </p>
        {:else}
          <button
            type="button"
            disabled={submitting}
            onclick={handleOAuth}
            class="rounded-control border border-border px-4 py-2 text-sm font-medium text-content transition-opacity disabled:opacity-60"
          >
            Sign in with your homeserver
          </button>
        {/if}
      {/if}
    </form>
  </div>
</main>
{/if}
