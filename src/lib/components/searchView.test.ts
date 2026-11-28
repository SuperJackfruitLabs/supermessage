import { describe, expect, it } from "vitest";
import {
  createLatestOnly,
  escapeOutcome,
  projectSearchResults,
  rerunsOnScopeChange,
  roomLabel,
  scopedRoomId,
  searchHint,
  snippet,
  SNIPPET_MAX,
} from "./searchView";
import type { RoomRow, RoomSummary, SearchResult } from "$lib/ipc";

/** A row, since the roster carries rows. Only the name is read here. */
function room(id: string, name: string): RoomRow {
  return {
    room: summary(id, name),
    identity: { glyph: null, name, role: null, initial: name.slice(0, 1).toUpperCase() },
    preview: null,
    affordance: "compose",
  };
}

function summary(id: string, name: string): RoomSummary {
  return {
    id,
    name,
    avatarUrl: null,
    unread: 0,
    lastMessage: null,
    lastMessageIsOwn: false,
    lastMessageNamesSender: false,
    lastEventType: null,
    lastActivityMs: null,
  runtime: null,
    membership: "joined",
    encrypted: true,
  };
}

const HIT: SearchResult = {
  eventId: "$one",
  roomId: "!echo:example.org",
  sender: "@agent_echo:example.org",
  body: "the migration finished",
  timestampMs: 1_700_000_000_000,
};

describe("snippet", () => {
  it("collapses a multi-line message to one line", () => {
    // A hit inside a fenced block or a long answer is the common case in these
    // rooms; a row that grows to forty lines stops being a list.
    expect(snippet("one\n\n  two   three\n")).toBe("one two three");
  });

  it("bounds a long message with an ellipsis", () => {
    const long = "x".repeat(SNIPPET_MAX + 50);
    const result = snippet(long);

    expect(result).toHaveLength(SNIPPET_MAX);
    expect(result.endsWith("…")).toBe(true);
  });

  it("leaves a short message alone", () => {
    expect(snippet("short")).toBe("short");
  });
});

describe("roomLabel", () => {
  it("names the room from the roster", () => {
    expect(roomLabel("!echo:example.org", [room("!echo:example.org", "analyst-echo")])).toBe(
      "analyst-echo",
    );
  });

  it("falls back to the room id rather than inventing a name", () => {
    // Search reaches rooms the current space filter hides, so a hit from a
    // room the roster does not list is a real case. An id is ugly and true.
    expect(roomLabel("!elsewhere:example.org", [])).toBe("!elsewhere:example.org");
  });
});

describe("projectSearchResults", () => {
  it("carries what a row needs and nothing else", () => {
    const [view] = projectSearchResults([HIT], [room("!echo:example.org", "analyst-echo")]);

    expect(view).toEqual({
      eventId: "$one",
      roomId: "!echo:example.org",
      roomLabel: "analyst-echo",
      sender: "@agent_echo:example.org",
      snippet: "the migration finished",
      timestampMs: 1_700_000_000_000,
    });
  });
});

describe("searchHint", () => {
  const scope = { roomId: "!echo:example.org", name: "Echo" };
  it("names the room when narrowed", () => {
    expect(searchHint(scope, true)).toBe("Find a message in Echo.");
  });
  it("reads across rooms when widened", () => {
    expect(searchHint(scope, false)).toBe("Find a message across your rooms.");
  });
  it("reads across rooms with no scope, even if narrowed is true", () => {
    expect(searchHint(null, true)).toBe("Find a message across your rooms.");
  });
});

describe("scopedRoomId", () => {
  const scope = { roomId: "!echo:example.org", name: "Echo" };
  it("gives the room id when narrowed", () => {
    expect(scopedRoomId(scope, true)).toBe("!echo:example.org");
  });
  it("gives undefined when widened or unscoped", () => {
    expect(scopedRoomId(scope, false)).toBeUndefined();
    expect(scopedRoomId(null, true)).toBeUndefined();
  });
});

describe("createLatestOnly", () => {
  it("only the most recently begun request is current", () => {
    const latest = createLatestOnly();
    const first = latest.begin();
    expect(latest.isCurrent(first)).toBe(true);
    const second = latest.begin();
    expect(latest.isCurrent(first)).toBe(false);
    expect(latest.isCurrent(second)).toBe(true);
  });
});

describe("rerunsOnScopeChange", () => {
  const base = { changed: true, searched: true, term: "build" };
  it("re-runs a search that was made", () => {
    expect(rerunsOnScopeChange(base)).toBe(true);
  });
  it("does not run before a search, without a change, or without a term", () => {
    expect(rerunsOnScopeChange({ ...base, searched: false })).toBe(false);
    expect(rerunsOnScopeChange({ ...base, changed: false })).toBe(false);
    expect(rerunsOnScopeChange({ ...base, term: "  " })).toBe(false);
  });
});

describe("escapeOutcome", () => {
  it("embedded, Escape clears the term and keeps the panel", () => {
    expect(escapeOutcome(true)).toBe("clear");
  });
  it("the overlay still closes on Escape", () => {
    expect(escapeOutcome(false)).toBe("close");
  });
});
