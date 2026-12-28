// SPDX-License-Identifier: GPL-3.0-or-later
// libxaac leaves broken streams by longjmp, which plain WebAssembly doesn't
// have: a trap instead, and the page starts a new instance.
#pragma once
typedef int jmp_buf[1];
#define setjmp(b) ((void)(b), 0)
#define longjmp(b, v) __builtin_trap()
