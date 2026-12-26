// SPDX-License-Identifier: GPL-3.0-or-later
// Reading the config's JSON Schema (as schemars writes it) for the form:
// which editor a field gets, and parsing its text back.

import { t } from "../i18n.ts";
import type { Json } from "./api.ts";

export interface Schema {
  $ref?: string;
  $defs?: Record<string, Schema>;
  type?: string | string[];
  description?: string;
  properties?: Record<string, Schema>;
  oneOf?: Schema[];
  enum?: Json[];
  const?: Json;
  default?: Json;
  format?: string;
  minimum?: number;
  maximum?: number;
}

/** `s` with a `$ref` replaced by its definition (keeping the field's own
 * description and default). */
export function resolve(s: Schema, root: Schema): Schema {
  if (!s.$ref) return s;
  const name = s.$ref.replace(/^#\/\$defs\//, "");
  const d = root.$defs?.[name] ?? {};
  return { ...d, description: s.description ?? d.description, default: s.default ?? d.default };
}

export type Kind =
  | { kind: "object"; fields: [string, Schema][] }
  | { kind: "choice"; options: { value: string; help?: string }[]; nullable: boolean }
  | { kind: "bool" }
  | { kind: "number"; integer: boolean; nullable: boolean; negative: boolean }
  | { kind: "text"; nullable: boolean }
  | { kind: "json" };

function types(s: Schema): string[] {
  return s.type === undefined ? [] : Array.isArray(s.type) ? s.type : [s.type];
}

/** The editor for (resolved) schema `s`. */
export function kindOf(s: Schema): Kind {
  const ty = types(s);
  const nullable = ty.includes("null");
  if (s.properties) return { kind: "object", fields: Object.entries(s.properties) };
  const consts = s.oneOf?.every((o) => typeof o.const === "string");
  if (s.oneOf && consts) {
    return { kind: "choice", options: s.oneOf.map((o) => ({ value: o.const as string, help: o.description })), nullable };
  }
  if (s.enum?.every((v) => typeof v === "string" || v === null)) {
    return {
      kind: "choice",
      options: s.enum.filter((v): v is string => v !== null).map((v) => ({ value: v })),
      nullable: nullable || s.enum.includes(null),
    };
  }
  const base = ty.filter((x) => x !== "null");
  if (base.length === 1) {
    if (base[0] === "boolean") return { kind: "bool" };
    if (base[0] === "integer" || base[0] === "number") return { kind: "number", integer: base[0] === "integer", nullable, negative: !(s.minimum !== undefined && s.minimum >= 0) };
    if (base[0] === "string") return { kind: "text", nullable };
  }
  return { kind: "json" };
}

/** A setting's doc comment as help: its first sentence, and the rest
 * (null when it is short enough to show whole). */
export function helpParts(description: string): [string, string | null] {
  const d = description.replace(/`/g, "").replace(/\s+/g, " ").trim();
  if (d.length <= 110) return [d, null];
  // a sentence's end: not after an abbreviation or inside brackets
  for (const m of d.matchAll(/\. (?=\S)/g)) {
    const head = d.slice(0, m.index + 1);
    if (/\b(e\.g|i\.e|etc|incl|no|vs)\.$/i.test(head) || head.length < 20 || (head.split("(").length !== head.split(")").length)) continue;
    const rest = d.slice(m.index + 2);
    return rest.length < 30 ? [d, null] : [head, rest];
  }
  return [d, null];
}

/** Whether a setting (or one inside it) is about `q`: its name, its label
 * or its help. */
export function matches(path: string[], schema: Schema, root: Schema, q: string): boolean {
  const s = resolve(schema, root);
  const text = `${path.join(".")} ${label(path[path.length - 1] ?? "")} ${s.description ?? ""}`.toLowerCase();
  return text.includes(q) || Object.entries(s.properties ?? {}).some(([k, v]) => matches([...path, k], v, root, q));
}

/** Text of a scalar for an input. */
export function show(v: Json | undefined): string {
  if (v === null || v === undefined) return "";
  return typeof v === "object" ? JSON.stringify(v) : String(v);
}

/** Parse an input's text for `k`; an error message instead of a value. */
export function parse(k: Kind, text: string): { value: Json } | { error: string } {
  const trimmed = text.trim();
  switch (k.kind) {
    case "number": {
      if (trimmed === "") return k.nullable ? { value: null } : { error: t("a number is needed") };
      const x = Number(trimmed);
      if (!Number.isFinite(x)) return { error: t("not a number") };
      if (k.integer && (!Number.isInteger(x) || (x < 0 && !k.negative))) return { error: t("a whole number is needed") };
      return { value: x };
    }
    case "text":
      return trimmed === "" && k.nullable ? { value: null } : { value: text };
    case "json":
      try {
        return { value: JSON.parse(trimmed) as Json };
      } catch (e) {
        return { error: (e as Error).message };
      }
    default:
      return { error: t("not a text field") };
  }
}

/** Equal as JSON (key order ignored). */
export function same(a: Json | undefined, b: Json | undefined): boolean {
  if (a === b) return true;
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  return ka.every((k) => same((a as Record<string, Json>)[k], (b as Record<string, Json>)[k]));
}

/** `obj` with the value at `path` replaced (copies along the path). */
export function setIn(obj: Json, path: string[], v: Json): Json {
  if (path.length === 0) return v;
  const o = (obj && typeof obj === "object" && !Array.isArray(obj) ? obj : {}) as Record<string, Json>;
  const [k, ...rest] = path;
  return { ...o, [k]: setIn(o[k] ?? null, rest, v) };
}

export function getIn(obj: Json | undefined, path: string[]): Json | undefined {
  let o = obj;
  for (const k of path) {
    if (!o || typeof o !== "object" || Array.isArray(o)) return undefined;
    o = o[k];
  }
  return o;
}

/** "wf_budget" -> "WF budget", "atten_db" -> "Attenuator (dB)" */
export function label(key: string): string {
  if (key === "dxspots") return "DX spots";
  if (key === "freedv") return "FreeDV stations";
  if (key === "update") return "OS updates";
  if (key === "timecode") return "Time codes";
  if (key === "timesync") return "Time sync";
  const units: Record<string, string> = { db: "(dB)", hz: "(Hz)", mhz: "(MHz)", ms: "(ms)", s: "(s)", w: "(W)", ma: "(mA)", dbw: "(dBW)", minutes: "(minutes)", hours: "(hours)", atten: "attenuator", freq: "frequency", ssn: "sunspot number", kp: "Kp", pskreporter: "PSKReporter", wsprnet: "WSPRnet", smeter: "S-meter" };
  const words = key.split("_").map((w, i) => (["wf", "ip", "tls", "iq", "adc", "ui", "hpsdr", "ca", "de", "dx", "mqtt", "gps", "lan", "ext", "clk", "pga", "url", "pps", "id", "db"].includes(w) && !(i > 0 && units[w]) ? w.toUpperCase() : i > 0 || w.length > 2 ? (units[w] ?? w) : w));
  const s = words.join(" ");
  return s.charAt(0).toUpperCase() + s.slice(1);
}
