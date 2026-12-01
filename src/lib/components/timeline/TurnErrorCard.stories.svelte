<script module lang="ts">
  import { defineMeta } from "@storybook/addon-svelte-csf";

  import { turnErrorCard } from "$lib/fixtures";

  import TurnErrorCard from "./TurnErrorCard.svelte";

  const { Story } = defineMeta({
    title: "Timeline/TurnErrorCard",
    component: TurnErrorCard,
    parameters: {
      docs: {
        description: {
          component:
            "An agent's failed turn, decided by core::turn_error: the kind's " +
            "wording, the model it happened on, the provider's own words, " +
            "the harness that ran it and what retrying would do, then the " +
            "models it fell back to behind a disclosure. Every value is " +
            "plain text.",
        },
      },
    },
  });
</script>

<!-- A usage limit: the harness, and "Trying again won't help." because the hub said so. -->
<Story
  name="Usage limit"
  play={async ({ canvasElement }) => {
    const retry = canvasElement.querySelector("[data-testid='turn-error-retry']");
    if (retry?.textContent?.trim() !== "Trying again won't help.") throw new Error("the retry hint is missing");
  }}
>
  {#snippet template()}
    <div class="w-[72ch] max-w-full font-sans">
      <TurnErrorCard card={turnErrorCard} />
    </div>
  {/snippet}
</Story>

<!-- The sender said nothing about retrying, and named no harness: neither line is drawn. -->
<Story name="Nothing said about retrying">
  {#snippet template()}
    <div class="w-[72ch] max-w-full font-sans">
      <TurnErrorCard card={{ ...turnErrorCard, harness: "", retryable: null, retryHint: null }} />
    </div>
  {/snippet}
</Story>
