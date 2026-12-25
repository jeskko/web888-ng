// SPDX-License-Identifier: GPL-3.0-or-later
// The configuration form, built from the schema the server serves: one
// fieldset per section, an editor per field by its type, the field's doc
// comment as help. One section shows at a time (`#/admin/config/<name>`),
// or what a search finds in all of them. Edits are checked by the server
// as you go (what applies at once, what needs a restart); Save writes the
// file, every section's edits together.

import type { ComponentChildren } from "preact";
import { useEffect, useMemo, useState } from "preact/hooks";
import { t, tx } from "../i18n.ts";
import { call, get, type Changes, type ConfigView, type Json } from "./api.ts";
import { part } from "./part.ts";
import { getIn, helpParts, kindOf, label, matches, parse, resolve, same, setIn, show, type Schema } from "./schema.ts";

interface Ctx {
  root: Schema;
  file: Json;
  running: Json;
  draft: Json;
  readOnly: boolean;
  /** what the search looks for (lower case), or "" */
  find: string;
  set(path: string[], v: Json): void;
  error(path: string[], msg: string | null): void;
}

function Help({ s }: { s: Schema }) {
  const [open, setOpen] = useState(false);
  if (!s.description) return null;
  const [head, rest] = helpParts(s.description);
  return (
    <div class="help">
      {head}{" "}
      {rest && open && `${rest} `}
      {rest && (
        <button type="button" class="link" aria-expanded={open} onClick={() => setOpen(!open)}>
          {/* i18n: a setting's help cut to its first sentence: show the rest / hide it again */}
          {open ? t("less") : t("more")}
        </button>
      )}
    </div>
  );
}

/** Notes beside a field: changed in the form, or running with another value. */
function Notes({ ctx, path }: { ctx: Ctx; path: string[] }) {
  const f = getIn(ctx.file, path);
  const r = getIn(ctx.running, path);
  const d = getIn(ctx.draft, path);
  return (
    <>
      {!same(d, f) && <span class="tag edit">{t("changed")}</span>}
      {!same(r, f) && (
        <span class="tag" title={t("The server runs with another value: given on its command line (which overrides the file), or saved and waiting for a restart")}>
          {t("running with {value}", { value: show(r ?? null) || t("none") })}
        </span>
      )}
    </>
  );
}

function TextField({ ctx, path, s }: { ctx: Ctx; path: string[]; s: Schema }) {
  const k = kindOf(s);
  const v = getIn(ctx.draft, path);
  const [text, setText] = useState(k.kind === "json" ? JSON.stringify(v ?? null) : show(v ?? null));
  const [err, setErr] = useState<string | null>(null);
  const onInput = (text: string) => {
    setText(text);
    const p = parse(k, text);
    const e = "error" in p ? p.error : null;
    setErr(e);
    ctx.error(path, e);
    if ("value" in p) ctx.set(path, p.value);
  };
  const nullable = (k.kind === "number" || k.kind === "text") && k.nullable;
  return (
    <>
      <input
        class={err ? "bad" : ""}
        aria-labelledby={`${fieldId(path)}-l`}
        aria-invalid={err ? true : undefined}
        aria-describedby={err ? `${fieldId(path)}-err` : undefined}
        // secrets in the config (e.g. [mqtt] password) aren't shown
        type={(path[path.length - 1] === "password" ? "password" : "text") as "text"}
        autocomplete="off"
        value={text}
        disabled={ctx.readOnly}
        placeholder={nullable ? t("(none)") : ""}
        spellcheck={false}
        onInput={(e) => onInput((e.target as HTMLInputElement).value)}
      />
      {err && (
        <span class="warn" id={`${fieldId(path)}-err`}>
          {err}
        </span>
      )}
    </>
  );
}

function Field({ ctx, path, schema }: { ctx: Ctx; path: string[]; schema: Schema }) {
  const s = resolve(schema, ctx.root);
  const k = kindOf(s);
  const key = path[path.length - 1];
  const hidden = !!ctx.find && !matches(path, schema, ctx.root, ctx.find) && !path.slice(0, -1).some((n) => label(n).toLowerCase().includes(ctx.find));
  if (k.kind === "object") {
    return (
      <fieldset class="sub" hidden={hidden}>
        <legend>{label(key)}</legend>
        <Help s={s} />
        {k.fields.map(([name, fs]) => (
          <Field key={name} ctx={ctx} path={[...path, name]} schema={fs} />
        ))}
      </fieldset>
    );
  }
  const v = getIn(ctx.draft, path);
  let editor;
  if (k.kind === "bool") {
    editor = (
      <input
        type="checkbox"
        checked={v === true}
        disabled={ctx.readOnly}
        onChange={(e) => ctx.set(path, (e.target as HTMLInputElement).checked)}
      />
    );
  } else if (k.kind === "choice") {
    editor = (
      <select
        value={typeof v === "string" ? v : ""}
        disabled={ctx.readOnly}
        onChange={(e) => {
          const x = (e.target as HTMLSelectElement).value;
          ctx.set(path, x === "" ? null : x);
        }}
      >
        {k.nullable && <option value="">{t("(none)")}</option>}
        {k.options.map((o) => (
          <option value={o.value} title={o.help}>
            {o.value}
          </option>
        ))}
      </select>
    );
  } else {
    editor = <TextField ctx={ctx} path={path} s={s} />;
  }
  const choiceHelp = k.kind === "choice" ? k.options.find((o) => o.value === v)?.help : undefined;
  return (
    <div class="field" hidden={hidden}>
      <label class="name" id={`${fieldId(path)}-l`} title={path.join(".")}>
        {label(key)}
      </label>
      <div class="value" role="group" aria-labelledby={`${fieldId(path)}-l`}>
        <div class="line">
          {editor}
          <Notes ctx={ctx} path={path} />
        </div>
        <Help s={s} />
        {choiceHelp && <div class="help">{choiceHelp.replace(/`/g, "")}</div>}
      </div>
    </div>
  );
}

/** An id for a settings field's elements (its label, its error). */
const fieldId = (path: (string | number)[]) => `cfg-${path.join("-").replace(/[^\w-]/g, "_")}`;

/** Edits not saved when the page was left for another tab, and the file
 * they were made to. */
let left: { file: Json; draft: Json } | null = null;

export function ConfigPage({ onRestart, backup }: { onRestart(): void; backup: ComponentChildren }) {
  const [schema, setSchema] = useState<Schema | null>(null);
  const [cfg, setCfg] = useState<ConfigView | null>(null);
  const [draft, setDraft] = useState<Json>(null);
  /** Bumped to rebuild the fields (load, revert). */
  const [gen, setGen] = useState(0);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [check, setCheck] = useState<Changes | string | null>(null);
  const [saved, setSaved] = useState<Changes | null>(null);
  const [fail, setFail] = useState("");
  const [find, setFind] = useState("");

  const load = async () => {
    try {
      const [s, c] = await Promise.all([get<Schema>("api/admin/schema"), get<ConfigView>("api/admin/config")]);
      setSchema(s);
      setCfg(c);
      // (edits to a file changed since are let go)
      setDraft(left && same(left.file, c.file) ? left.draft : c.file);
      setErrors({});
      setGen((g) => g + 1);
    } catch (e) {
      setFail((e as Error).message);
    }
  };
  useEffect(() => void load(), []);

  const dirty = cfg !== null && !same(draft, cfg.file);
  useEffect(() => {
    if (cfg) left = dirty ? { file: cfg.file, draft } : null;
  }, [cfg, draft, dirty]);
  const hasErrors = Object.keys(errors).length > 0;

  // the server says what the edits would need
  useEffect(() => {
    if (!dirty || hasErrors) {
      setCheck(null);
      return;
    }
    const timer = window.setTimeout(() => {
      call<Changes>("POST", "api/admin/config/validate", draft)
        .then(setCheck)
        .catch((e: Error) => setCheck(e.message));
    }, 400);
    return () => clearTimeout(timer);
  }, [draft, dirty, hasErrors]);

  const ctx = useMemo<Ctx | null>(
    () =>
      schema && cfg
        ? {
            root: schema,
            file: cfg.file,
            running: cfg.running,
            draft,
            readOnly: !cfg.writable,
            find: find.trim().toLowerCase(),
            set: (path, v) => {
              setSaved(null);
              setDraft((d) => setIn(d, path, v));
            },
            error: (path, msg) =>
              setErrors((es) => {
                const k = path.join(".");
                if ((es[k] ?? null) === msg) return es;
                const n = { ...es };
                if (msg === null) delete n[k];
                else n[k] = msg;
                return n;
              }),
          }
        : null,
    [schema, cfg, draft, find],
  );

  const save = async () => {
    setFail("");
    try {
      const r = await call<Changes>("PUT", "api/admin/config", draft);
      left = null;
      await load();
      setSaved(r);
    } catch (e) {
      setFail((e as Error).message);
    }
  };

  if (fail && !ctx) return <p class="warn">{fail}</p>;
  if (!ctx || !schema) return <p class="dim">{t("Loading…")}</p>;
  const sections = Object.entries(schema.properties ?? {});
  const names = [...sections.map(([n]) => n), BACKUP];
  const here = names.includes(part.value) ? part.value : names[0];
  const found = ctx.find ? sections.filter(([n, s]) => matches([n], s, schema, ctx.find)).map(([n]) => n) : null;
  const shown = (n: string) => (found ? found.includes(n) : n === here);
  return (
    <div class="configwrap">
      <SectionIndex
        names={found ?? names}
        here={found ? null : here}
        find={find}
        setFind={setFind}
        state={(n) => (Object.keys(errors).some((e) => e === n || e.startsWith(`${n}.`)) ? "error" : !same(getIn(draft, [n]), getIn(cfg?.file, [n])) ? "changed" : null)}
      />
      <div>
        <div class="config">
          {!cfg?.writable && <p class="warn">{t("This server has no config file to write; the form is read-only.")}</p>}
          {cfg?.warnings?.length ? (
            <div class="warn" role="alert">
              {t("The config file has settings this server can't use. They are left out and their defaults hold; saving here writes the file without them:")}
              <ul>
                {cfg.warnings.map((w) => (
                  <li key={w}>{w}</li>
                ))}
              </ul>
            </div>
          ) : null}
          <div class="savebar" hidden={!found && here === BACKUP}>
            <button class="primary" disabled={!dirty || hasErrors || !cfg?.writable} onClick={save}>
              {t("Save")}
            </button>
            <button
              disabled={!dirty}
              onClick={() => {
                left = null;
                void load();
              }}
            >
              {t("Revert")}
            </button>
            {hasErrors && <span class="warn" role="alert">{t("Fix the marked fields first.")}</span>}
            {!hasErrors && typeof check === "string" && <span class="warn">{check}</span>}
            {!hasErrors && check && typeof check !== "string" && <ChangeNote c={check} />}
            {saved && (
              <>
                <span class="ok" role="status">{t("Saved.")}</span>
                <ChangeNote c={saved} />
                {saved.restart.length > 0 && <button onClick={onRestart}>{t("Restart now")}</button>}
              </>
            )}
            {fail && <span class="warn" role="alert">{fail}</span>}
            {!dirty && !hasErrors && !saved && cfg?.path && <span class="dim">{tx("Saved in {file}", { file: <code>{cfg.path}</code> })}</span>}
          </div>
          {found?.length === 0 && <p class="dim">{t("No setting matches.")}</p>}
          <div key={gen}>
            {sections.map(([name, s]) => {
              const r = resolve(s, schema);
              return (
                <fieldset key={name} id={`cfg-${name}`} hidden={!shown(name)}>
                  <legend>{label(name)}</legend>
                  <Help s={r} />
                  {kindOf(r).kind === "object" ? (
                    Object.entries(r.properties ?? {}).map(([f, fs]) => (
                      <Field key={f} ctx={ctx} path={[name, f]} schema={fs} />
                    ))
                  ) : (
                    <Field ctx={ctx} path={[name]} schema={s} />
                  )}
                </fieldset>
              );
            })}
          </div>
        </div>
        {!found && here === BACKUP && backup}
      </div>
    </div>
  );
}

/** The last entry beside the sections: the settings' backup. */
const BACKUP = "backup";
const sectionName = (n: string) => (n === BACKUP ? t("Backup") : label(n));

/** A search over the settings and the list of the sections (a drop-down
 * on a narrow screen); those with unsaved edits or errors marked. */
function SectionIndex({ names, here, find, setFind, state }: { names: string[]; here: string | null; find: string; setFind(s: string): void; state(n: string): "changed" | "error" | null }) {
  const go = (n: string) => {
    setFind("");
    location.hash = `#/admin/config/${n}`;
    document.querySelector(".admin .page")?.scrollTo(0, 0);
  };
  return (
    <div class="cfg-nav">
      <input type="search" aria-label={t("Find a setting")} placeholder={t("Find a setting")} value={find} onInput={(e) => setFind((e.target as HTMLInputElement).value)} />
      {/* i18n: the list of the configuration's sections beside the form */}
      <select aria-label={t("Sections")} value={here ?? ""} onChange={(e) => go((e.target as HTMLSelectElement).value)}>
        {here === null && <option value="">{t("Found in")}</option>}
        {names.map((n) => (
          <option key={n} value={n}>
            {sectionName(n)}
          </option>
        ))}
      </select>
      <nav aria-label={t("Sections")}>
        {names.map((n) => {
          const s = state(n);
          return (
            <a
              key={n}
              href={`#/admin/config/${n}`}
              class={here === n ? "on" : ""}
              aria-current={here === n ? "true" : undefined}
              onClick={(e) => {
                e.preventDefault();
                go(n);
              }}
            >
              {sectionName(n)}
              {s && <span class={s === "error" ? "warn" : "dim"}>{s === "error" ? t("error") : t("changed")}</span>}
            </a>
          );
        })}
      </nav>
    </div>
  );
}

function ChangeNote({ c }: { c: Changes }) {
  if (c.restart.length > 0) {
    return <span class="warn">{t("Needs a restart: {what}.", { what: c.restart.join(", ") })}</span>;
  }
  return <span class="dim">{c.live ? t("Applies at once.") : t("No change for the running server.")}</span>;
}
