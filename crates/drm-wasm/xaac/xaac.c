// SPDX-License-Identifier: GPL-3.0-or-later
// A small face for libxaac's decoder, for the web UI's DRM sound: one
// decoder, one whole frame a call. Built by scripts/build-xaac.sh.
//
//   xaac_input()          where configurations and frames go (XAAC_MAX octets)
//   xaac_open(n)          a new decoder for the AudioSpecificConfig of n
//                         octets there; 0, or libxaac's error
//   xaac_decode(n)        decodes the frame of n octets there; how many
//                         samples (each channel's) are at xaac_output(),
//                         16-bit, interleaved; negative: an error
//   xaac_rate(), xaac_channels()   of the output, after the first frame

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "ixheaac_type_def.h"
#include "ixheaac_error_standards.h"
#include "ixheaacd_apicmd_standards.h"
#include "ixheaacd_memory_standards.h"
#include "ixheaacd_aac_config.h"

#define API __attribute__((visibility("default")))
#define XAAC_MAX 6144

IA_ERRORCODE ixheaacd_dec_api(pVOID, WORD32 cmd, WORD32 idx, pVOID value);

static uint8_t input[XAAC_MAX];
static void *blocks[16];
static int n_blocks;
static void *obj;
static uint8_t *in;
static int16_t *out;
static uint32_t in_size;
static int ready;
static int32_t rate, channels;

static void *alloc(size_t n, size_t align) {
  if (n_blocks == 16) return 0;
  uint8_t *p = calloc(1, n + align);
  if (!p) return 0;
  blocks[n_blocks++] = p;
  return p + (align - (uintptr_t)p % align) % align;
}

static int call(int cmd, int idx, void *v) { return ixheaacd_dec_api(obj, cmd, idx, v); }

#define TRY(x)                                  \
  do {                                          \
    int e = (x);                                \
    if (e & IA_FATAL_ERROR) return e;           \
  } while (0)

static int set(int what, uint32_t v) { return call(IA_API_CMD_SET_CONFIG_PARAM, what, &v); }

// a header or first frame; the octets used
static int start(uint32_t n, uint32_t *done, int32_t *used) {
  TRY(call(IA_API_CMD_SET_INPUT_BYTES, 0, &n));
  int e = call(IA_API_CMD_INIT, IA_CMD_TYPE_INIT_PROCESS, 0);
  if (e & IA_FATAL_ERROR) return e;
  TRY(call(IA_API_CMD_INIT, IA_CMD_TYPE_INIT_DONE_QUERY, done));
  TRY(call(IA_API_CMD_GET_CURIDX_INPUT_BUF, 0, used));
  return 0;
}

API uint8_t *xaac_input(void) { return input; }
API int16_t *xaac_output(void) { return out; }
API int xaac_rate(void) { return rate; }
API int xaac_channels(void) { return channels; }

API int xaac_open(uint32_t n) {
  while (n_blocks) free(blocks[--n_blocks]);
  ready = rate = channels = 0;
  in = 0;
  out = 0;
  obj = 0;
  if (n > XAAC_MAX) return IA_FATAL_ERROR;
  uint32_t size, mems;
  TRY(call(IA_API_CMD_GET_API_SIZE, 0, &size));
  if (!(obj = alloc(size, 8))) return IA_FATAL_ERROR;
  TRY(call(IA_API_CMD_INIT, IA_CMD_TYPE_INIT_API_PRE_CONFIG_PARAMS, 0));
  TRY(set(IA_XHEAAC_DEC_CONFIG_PARAM_PCM_WDSZ, 16));
  TRY(set(IA_XHEAAC_DEC_CONFIG_PARAM_MP4FLAG, 1));
  TRY(set(IA_XHEAAC_DEC_CONFIG_PARAM_TOSTEREO, 0));
  TRY(call(IA_API_CMD_GET_MEMTABS_SIZE, 0, &size));
  void *tabs = alloc(size, 8);
  if (!tabs) return IA_FATAL_ERROR;
  TRY(call(IA_API_CMD_SET_MEMTABS_PTR, 0, tabs));
  TRY(call(IA_API_CMD_INIT, IA_CMD_TYPE_INIT_API_POST_CONFIG_PARAMS, 0));
  TRY(call(IA_API_CMD_GET_N_MEMTABS, 0, &mems));
  for (uint32_t i = 0; i < mems; i++) {
    uint32_t align, type;
    TRY(call(IA_API_CMD_GET_MEM_INFO_SIZE, i, &size));
    TRY(call(IA_API_CMD_GET_MEM_INFO_ALIGNMENT, i, &align));
    TRY(call(IA_API_CMD_GET_MEM_INFO_TYPE, i, &type));
    void *p = alloc(size, align < 8 ? 8 : align);
    if (!p) return IA_FATAL_ERROR;
    TRY(call(IA_API_CMD_SET_MEM_PTR, i, p));
    if (type == IA_MEMTYPE_INPUT) in = p, in_size = size;
    if (type == IA_MEMTYPE_OUTPUT) out = p;
  }
  if (!in || !out || n > in_size) return IA_FATAL_ERROR;
  memcpy(in, input, n);
  uint32_t done;
  int32_t used;
  return start(n, &done, &used);
}

API int xaac_decode(uint32_t n) {
  if (!in || !n || n > in_size || n > XAAC_MAX) return IA_FATAL_ERROR;
  memset(in, 0, in_size);
  memcpy(in, input, n);
  if (!ready) {
    uint32_t done = 0;
    int32_t used = 0;
    TRY(start(n, &done, &used));
    if (!done) return 0;
    ready = 1;
    if (used) return 0;
  }
  TRY(call(IA_API_CMD_SET_INPUT_BYTES, 0, &n));
  int e = call(IA_API_CMD_EXECUTE, IA_CMD_TYPE_DO_EXECUTE, 0);
  if (e & IA_FATAL_ERROR) return e;
  int32_t bytes = 0;
  TRY(call(IA_API_CMD_GET_OUTPUT_BYTES, 0, &bytes));
  TRY(call(IA_API_CMD_GET_CONFIG_PARAM, IA_XHEAAC_DEC_CONFIG_PARAM_SAMP_FREQ, &rate));
  TRY(call(IA_API_CMD_GET_CONFIG_PARAM, IA_XHEAAC_DEC_CONFIG_PARAM_NUM_CHANNELS, &channels));
  // (errors that aren't fatal: a frame it made nothing of)
  if (e) memset(out, 0, bytes);
  return channels > 0 ? bytes / 2 / channels : 0;
}
