# RADE and FARGAN in the FreeDV receiver

The FreeDV decoder of the web UI (`crates/rade`, `crates/rade-wasm`,
`rade.wasm`) contains work of others:

* **RADE V2**, the modem and codec of FreeDV in one neural network, by
  David Rowe (<https://github.com/drowe67/radae>) with Jean-Marc Valin.
  `src/modem.rs` and `src/net.rs` are a Rust port of the receiving half of
  **rade_c** (<https://github.com/freedv/rade_c>, commit 9d7a950,
  2026-12-17), © 2024-2026 David Rowe and Peter B Marks, BSD 2-Clause.
  `model/rade-v2.bin` holds its decoder's and frame sync's weights,
  converted by `tools/rade/weights.py`; `tests/over.bin` is made from its
  test recording.
* **The call sign beside the speech**, of **freedv-backend**
  (<https://github.com/freedv/freedv-backend>, commit 01468cc, 2026-12-26):
  `src/text.rs` is written after its `rade_text.cpp` and `ldpc_code.h`, and
  has the code's table from `HRA_56_56.h`; by Mooneer Salem, BSD 2-Clause.
* **FARGAN**, the neural vocoder, of **libopus** 1.6.1, by Jean-Marc
  Valin: `src/fargan.rs` and `src/nn.rs` are written after its
  `dnn/fargan.c`, `dnn/nnet.c` and `dnn/vec.h`, and `model/fargan.bin`
  holds its weights (as packed by the opus1 crate). BSD 3-Clause.

The changes from the originals are named at the top of the files.

## rade_c

> BSD 2-Clause License
>
> Copyright (c) 2026, Peter B Marks
>
> Redistribution and use in source and binary forms, with or without
> modification, are permitted provided that the following conditions are met:
>
> 1. Redistributions of source code must retain the above copyright notice, this
>    list of conditions and the following disclaimer.
>
> 2. Redistributions in binary form must reproduce the above copyright notice,
>    this list of conditions and the following disclaimer in the documentation
>    and/or other materials provided with the distribution.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
> AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
> IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
> DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE
> FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
> DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
> SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
> CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
> OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
> OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## freedv-backend (rade_text.cpp, ldpc_code.h, HRA_56_56.h)

> Author: Mooneer Salem. All rights reserved.
>
> Redistribution and use in source and binary forms, with or without
> modification, are permitted provided that the following conditions
> are met:
>
> - Redistributions of source code must retain the above copyright
> notice, this list of conditions and the following disclaimer.
>
> - Redistributions in binary form must reproduce the above copyright
> notice, this list of conditions and the following disclaimer in the
> documentation and/or other materials provided with the distribution.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
> ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
> LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
> A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
> OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
> EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
> PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
> PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
> LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
> NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
> SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## libopus

> Copyright 2026 restsend.com
> Copyright 2026 gaojiangjie <gaojiangjie@live.com>
>
> Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
>                     Jean-Marc Valin, Timothy B. Terriberry,
>                     CSIRO, Gregory Maxwell, Mark Borgerding,
>                     Erik de Castro Lopo, Mozilla, Amazon
> Copyright 2013 Koen Vos
> Copyright 2014-2020 Cisco Systems, Inc.
> Copyright 2014-2015 Vidyo
> Copyright 2017, 2021 Google Inc.
> Copyright 2018 David Rowe
> Copyright 2024 Arm Limited
>
> Redistribution and use in source and binary forms, with or without
> modification, are permitted provided that the following conditions
> are met:
>
> - Redistributions of source code must retain the above copyright
> notice, this list of conditions and the following disclaimer.
>
> - Redistributions in binary form must reproduce the above copyright
> notice, this list of conditions and the following disclaimer in the
> documentation and/or other materials provided with the distribution.
>
> - Neither the name of Internet Society, IETF or IETF Trust, nor the
> names of specific contributors, may be used to endorse or promote
> products derived from this software without specific prior written
> permission.
>
> THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
> ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
> LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
> A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
> OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
> EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
> PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
> PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
> LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
> NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
> SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
>
> The function cos_fdlibm in src/pvq.rs is translated from fdlibm
> (FreeBSD msun k_cos.c, k_sin.c and e_rem_pio2.c). k_cos.c and k_sin.c
> carry this notice:
>
> ====================================================
> Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
>
> Developed at SunSoft, a Sun Microsystems, Inc. business.
> Permission to use, copy, modify, and distribute this
> software is freely granted, provided that this notice
> is preserved.
> ====================================================
>
> e_rem_pio2.c carries this one:
>
> ====================================================
> Copyright (C) 1993 by Sun Microsystems, Inc. All rights reserved.
>
> Developed at SunPro, a Sun Microsystems, Inc. business.
> Permission to use, copy, modify, and distribute this
> software is freely granted, provided that this notice
> is preserved.
> ====================================================
>
> Opus is subject to the royalty-free patent licenses which are
> specified at:
>
> Xiph.Org Foundation:
> https://datatracker.ietf.org/ipr/1524/
>
> Microsoft Corporation:
> https://datatracker.ietf.org/ipr/1914/
>
> Broadcom Corporation:
> https://datatracker.ietf.org/ipr/1526/
