// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { PANEL_MIN, panelHeight, shownPanel, VIEW_MIN } from "../src/mpanel.ts";

test("which panel shows", () => {
  assert.equal(shownPanel([], [], "CW"), null);
  assert.equal(shownPanel(["CW", "RTTY"], ["CW", "RTTY"], "RTTY"), "RTTY"); // the last shown
  assert.equal(shownPanel(["CW", "RTTY"], ["CW"], "CW"), "RTTY"); // just turned on elsewhere
  assert.equal(shownPanel(["CW", "RTTY"], [], "RTTY"), "RTTY");
  assert.equal(shownPanel(["CW", "Map"], ["CW", "Map", "RTTY"], "RTTY"), "CW"); // the shown one closed
});

test("the panel's height leaves the waterfall some", () => {
  assert.equal(panelHeight(0.4, 544), 0.4);
  assert.equal(panelHeight(0.99, 544), 1 - VIEW_MIN / 544);
  assert.equal(panelHeight(0.01, 544), PANEL_MIN / 544);
  assert.equal(panelHeight(0.7, 200), 0.5); // no room for both: half each
});
