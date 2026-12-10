// SPDX-License-Identifier: GPL-3.0-or-later
import { test } from "node:test";
import assert from "node:assert/strict";
import { apiUrl, httpsOnly, httpsUrl } from "../src/url.ts";

test("API URLs sit next to the page", () => {
  assert.equal(apiUrl("api/login", "http://rx.example/"), "http://rx.example/api/login");
  assert.equal(apiUrl("api/login", "http://rx.example/#/admin"), "http://rx.example/api/login");
  assert.equal(apiUrl("api/auth", "http://rx.example:8073/index.html?x=1#f"), "http://rx.example:8073/api/auth");
  // under a sub-path behind a proxy, with and without the trailing slash
  assert.equal(apiUrl("api/markers?a=1&b=2", "https://proxy.example/sdr/rx1/"), "https://proxy.example/sdr/rx1/api/markers?a=1&b=2");
  assert.equal(apiUrl("api/auth", "https://proxy.example/sdr/rx1"), "https://proxy.example/sdr/api/auth");
});

test("a doubled slash in the page path keeps the host", () => {
  // string joining gave "//api/login": protocol-relative, host "api"
  const u = new URL(apiUrl("api/login", "http://rx.example//#/admin"));
  assert.equal(u.host, "rx.example");
  assert.equal(u.pathname, "//api/login");
  assert.equal(new URL(apiUrl("api/admin/x", "http://rx.example//evil.example/")).host, "rx.example");
});

test("the same page over HTTPS", () => {
  const loc = { host: "rx.example:8073", pathname: "/sdr/", search: "?a=1", hash: "#/admin" };
  assert.equal(httpsUrl(loc), "https://rx.example:8073/sdr/?a=1#/admin");
});

test("only https links are rendered", () => {
  assert.equal(httpsOnly("https://example.org/r/v1"), "https://example.org/r/v1");
  assert.equal(httpsOnly(""), "");
  assert.equal(httpsOnly("javascript:alert(1)"), "");
  assert.equal(httpsOnly("http://example.org/"), "");
  assert.equal(httpsOnly(" https://example.org/"), "");
  assert.equal(httpsOnly(null), "");
});
