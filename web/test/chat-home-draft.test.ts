// The draft the new-chat form keeps per device (`features/chat/chat-home-draft.ts`):
// what it stores, where, what it refuses to trust, and that a message on its
// way is no longer in it.
import assert from "node:assert/strict";
import test from "node:test";
import {
  EMPTY_CHAT_HOME_DRAFT,
  readChatHomeDraft,
  textAfterSend,
  writeChatHomeDraft,
  type ChatHomeDraft,
} from "../src/features/chat/chat-home-draft.js";
import { LOCAL } from "../src/lib/machines/key.js";
import { MemoryStorage } from "./storage.js";

const DRAFT: ChatHomeDraft = {
  text: "what changed in the build?",
  attachments: [{ path: "/home/demo/.remote-hand/uploads/u1/shot.png", name: "shot.png", isImage: true }],
  backend: "codex",
};

test("a draft is kept per device and read back as it was written", () => {
  const storage = new MemoryStorage();
  writeChatHomeDraft(storage, LOCAL, DRAFT);
  writeChatHomeDraft(storage, "d-b", { ...DRAFT, text: "another device", backend: "claude" });
  assert.deepEqual(readChatHomeDraft(storage, LOCAL), DRAFT);
  assert.equal(readChatHomeDraft(storage, "d-b").text, "another device");
  assert.deepEqual([...storage.values.keys()].sort(), ["rh.draft.new-chat", "rh.m/d-b/draft.new-chat"], "the local device keeps the plain key");
  assert.deepEqual(readChatHomeDraft(storage, "d-c"), EMPTY_CHAT_HOME_DRAFT, "a device with none has the empty one");
  assert.deepEqual(readChatHomeDraft(null, LOCAL), EMPTY_CHAT_HOME_DRAFT, "no storage, no draft");
});

test("a draft with no message removes the key: one sent or emptied leaves nothing behind, a backend alone included", () => {
  const storage = new MemoryStorage();
  writeChatHomeDraft(storage, LOCAL, DRAFT);
  writeChatHomeDraft(storage, LOCAL, { text: "", attachments: [], backend: "codex" });
  assert.equal(storage.values.size, 0);
  writeChatHomeDraft(storage, LOCAL, { text: "", attachments: DRAFT.attachments, backend: "claude" });
  assert.equal(readChatHomeDraft(storage, LOCAL).attachments.length, 1, "attachments alone are a message");
});

test("what cannot be read is dropped, not trusted", () => {
  const storage = new MemoryStorage({ "rh.draft.new-chat": "{not json" });
  assert.deepEqual(readChatHomeDraft(storage, LOCAL), EMPTY_CHAT_HOME_DRAFT);
  storage.setItem("rh.draft.new-chat", JSON.stringify({
    text: 7,
    backend: "acp",
    attachments: [{ path: "/a.png", name: "a.png", isImage: true }, { path: "", name: "b", isImage: false }, { name: "c", isImage: true }, null],
  }));
  assert.deepEqual(readChatHomeDraft(storage, LOCAL), {
    text: "",
    backend: "claude",
    attachments: [{ path: "/a.png", name: "a.png", isImage: true }],
  });
  const throwing = { getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); }, removeItem: () => undefined };
  assert.deepEqual(readChatHomeDraft(throwing, LOCAL), EMPTY_CHAT_HOME_DRAFT);
  assert.doesNotThrow(() => writeChatHomeDraft(throwing, LOCAL, DRAFT), "a full or refused storage only forgets");
});

test("an api draft offers no attachments: that backend takes text only", () => {
  const storage = new MemoryStorage({ "rh.draft.new-chat": JSON.stringify({ ...DRAFT, backend: "api" }) });
  assert.deepEqual(readChatHomeDraft(storage, LOCAL), { text: DRAFT.text, attachments: [], backend: "api" });
});

test("the message on its way leaves the text; what was written since the press stays", () => {
  assert.equal(textAfterSend("hello", null), "hello", "nothing on its way");
  assert.equal(textAfterSend("hello", "hello"), "");
  assert.equal(textAfterSend("  hello \n", "hello"), "", "the request carries it trimmed");
  assert.equal(textAfterSend("hello, and more", "hello"), "hello, and more");
  assert.equal(textAfterSend("", "Please look at the attached file(s)."), "");
});
