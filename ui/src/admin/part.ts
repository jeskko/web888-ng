// SPDX-License-Identifier: GPL-3.0-or-later
// The part of an admin page the address names: `#/admin/<tab>/<part>`,
// the configuration's section or the log shown.

import { signal } from "@preact/signals";

export const partFromHash = () => location.hash.split("/")[3] ?? "";
export const part = signal(partFromHash());
