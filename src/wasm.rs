use crate::overlay::layout::PieceLayout;
use crate::overlay::verify::{PieceOutcome, PieceVerifier};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
pub struct WasmPieceVerifier {
    verifier: PieceVerifier,
}

#[wasm_bindgen]
impl WasmPieceVerifier {
    #[wasm_bindgen(constructor)]
    pub fn new(
        total_length: u64,
        piece_length: u64,
        piece_count: usize,
        concatenated_hashes: &[u8],
    ) -> Result<WasmPieceVerifier, JsValue> {
        let layout = PieceLayout::new(piece_length, total_length)
            .map_err(|e| JsValue::from_str(&format!("{:?}", e)))?;

        if concatenated_hashes.len() != piece_count * 20 {
            return Err(JsValue::from_str(
                "concatenated_hashes length must be piece_count * 20",
            ));
        }

        let mut hashes = Vec::with_capacity(piece_count);
        for chunk in concatenated_hashes.chunks_exact(20) {
            let mut hash = [0u8; 20];
            hash.copy_from_slice(chunk);
            hashes.push(hash);
        }

        let verifier = PieceVerifier::new(layout, hashes)
            .map_err(|_| JsValue::from_str("failed to construct PieceVerifier"))?;

        Ok(WasmPieceVerifier { verifier })
    }

    #[wasm_bindgen]
    pub fn verify_piece(&self, index: usize, bytes: &[u8]) -> String {
        match self.verifier.verify_piece(index, bytes) {
            PieceOutcome::Verified => "Verified".to_string(),
            PieceOutcome::HashMismatch => "HashMismatch".to_string(),
            PieceOutcome::WrongLength { expected, got } => {
                format!("WrongLength: expected {}, got {}", expected, got)
            }
            PieceOutcome::UnknownPiece => "UnknownPiece".to_string(),
        }
    }
}
