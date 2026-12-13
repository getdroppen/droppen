// A transcript goes in at the cursor (`features/voice-input/insert.ts`): over
// the selection, with a space where words written with spaces need one, and
// none in Chinese or Japanese or before punctuation.
import assert from "node:assert/strict";
import test from "node:test";
import { insertAt } from "../src/features/voice-input/insert.js";

test("at the cursor, between words, a space on each side", () => {
  const at = insertAt("hello world", 5, 5, "big");
  assert.equal(at.text, "hello big world");
  assert.equal(at.piece, " big");
  assert.equal(at.caret, 9, "the cursor right after the transcript");
  assert.equal(insertAt("helloworld", 5, 5, "big").text, "hello big world");
});

test("over a selection, which it replaces", () => {
  const at = insertAt("call me tomorrow", 8, 16, "today");
  assert.equal(at.text, "call me today");
  assert.equal(at.start, 8);
  assert.equal(at.end, 16);
  // Selected backwards is the same selection.
  assert.equal(insertAt("call me tomorrow", 16, 8, "today").text, "call me today");
});

test("into an empty message, or at either end, as it is", () => {
  assert.equal(insertAt("", 0, 0, "hello").text, "hello");
  assert.equal(insertAt("world", 0, 0, "hello").text, "hello world");
  assert.equal(insertAt("hello", 5, 5, "world").text, "hello world");
  assert.equal(insertAt("hello ", 6, 6, "world").text, "hello world");
  assert.equal(insertAt("line\n", 5, 5, "next").text, "line\nnext");
});

test("Chinese and Japanese are joined without spaces", () => {
  assert.equal(insertAt("帮我看看", 4, 4, "这个错误").text, "帮我看看这个错误");
  assert.equal(insertAt("今日は", 3, 3, "晴れです").text, "今日は晴れです");
  assert.equal(insertAt("run", 3, 3, "测试").text, "run测试");
});

test("punctuation and brackets hug what they belong to", () => {
  assert.equal(insertAt("hello.", 5, 5, "world").text, "hello world.");
  assert.equal(insertAt("say ()", 5, 5, "this").text, "say (this)");
  assert.equal(insertAt("done", 4, 4, ", thanks").text, "done, thanks");
});

test("a cursor past the end lands at the end", () => {
  const at = insertAt("abc", 10, 12, "d");
  assert.equal(at.text, "abc d");
  assert.equal(at.start, 3);
  assert.equal(at.caret, 5);
});
