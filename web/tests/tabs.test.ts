import assert from "node:assert/strict";
import { test } from "node:test";
import { Tabs } from "../src/tabs.ts";

const names = (tabs: Tabs) =>
  tabs.all.map((tab) => (tab === tabs.on ? `[${tab.address}]` : tab.address)).join(" ");

test("tabs open, close and move, and there is always one", () => {
  const tabs = new Tabs("home");
  assert.equal(names(tabs), "[home]");
  const a = tabs.open("a");
  const b = tabs.open("b");
  assert.equal(names(tabs), "home a [b]");
  tabs.move(b, -5);
  assert.equal(names(tabs), "[b] home a");
  tabs.move(b, 1);
  assert.equal(names(tabs), "home [b] a");
  tabs.close(b);
  assert.equal(names(tabs), "home [a]", "the one that takes its place is shown");
  tabs.close(a);
  assert.equal(names(tabs), "[home]", "or the one before, at the end");
  tabs.close(tabs.on);
  assert.equal(names(tabs), "[home]");
  const keys = [tabs.open(), tabs.open()].map(({ key }) => key);
  assert.equal(new Set(keys).size, 2);
  const c = tabs.add("c", "C");
  assert.equal(names(tabs), "home home [home] c", "behind the one that is shown");
  assert.equal(c.name, "C");
  tabs.closeOthers(c);
  assert.equal(names(tabs), "[c]");
});

test("tabs are the same after a reload, and nothing wrong gets in", () => {
  const tabs = new Tabs("home");
  tabs.on.name = "Home";
  tabs.on = tabs.open("a");
  tabs.open("b");
  tabs.on = tabs.all[1] ?? tabs.on;
  const again = new Tabs("home", String(tabs));
  assert.equal(names(again), "home [a] b");
  assert.equal(again.all[0]?.name, "Home");
  for (const wrong of [null, "", "{", "[]", `{"tabs":7}`, `{"tabs":[null,{"address":5}],"shown":3}`]) {
    assert.equal(names(new Tabs("home", wrong)), "[home]", String(wrong));
  }
});
