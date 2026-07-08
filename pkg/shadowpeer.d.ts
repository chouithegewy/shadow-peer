/* tslint:disable */
/* eslint-disable */

export class WasmOverlayProtocol {
    free(): void;
    [Symbol.dispose](): void;
    decode_and_validate(bytes: Uint8Array): any;
    encode_block(message_id: string, piece: number, offset: number, data: Uint8Array): Uint8Array;
    encode_request(message_id: string, piece: number, offset: number, length: number): Uint8Array;
    constructor(job_id: string, total_length: bigint, piece_length: bigint, max_block_length: number);
}

export class WasmPieceVerifier {
    free(): void;
    [Symbol.dispose](): void;
    constructor(total_length: bigint, piece_length: bigint, piece_count: number, concatenated_hashes: Uint8Array);
    verify_piece(index: number, bytes: Uint8Array): string;
}

export function race_endpoints(): Promise<string>;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_wasmoverlayprotocol_free: (a: number, b: number) => void;
    readonly __wbg_wasmpieceverifier_free: (a: number, b: number) => void;
    readonly wasmoverlayprotocol_decode_and_validate: (a: number, b: number, c: number) => [number, number, number];
    readonly wasmoverlayprotocol_encode_block: (a: number, b: number, c: number, d: number, e: number, f: number, g: number) => [number, number, number, number];
    readonly wasmoverlayprotocol_encode_request: (a: number, b: number, c: number, d: number, e: number, f: number) => [number, number, number, number];
    readonly wasmoverlayprotocol_new: (a: number, b: number, c: bigint, d: bigint, e: number) => [number, number, number];
    readonly wasmpieceverifier_new: (a: bigint, b: bigint, c: number, d: number, e: number) => [number, number, number];
    readonly wasmpieceverifier_verify_piece: (a: number, b: number, c: number, d: number) => [number, number];
    readonly race_endpoints: () => any;
    readonly wasm_bindgen__convert__closures_____invoke__h855bc9edbae7051b: (a: number, b: number, c: any) => [number, number];
    readonly wasm_bindgen__convert__closures_____invoke__h091b7d8d084edd42: (a: number, b: number, c: any, d: any) => void;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_destroy_closure: (a: number, b: number) => void;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
