use crate::overlay::layout::PieceLayout;
use crate::overlay::protocol::{Envelope, OverlayMessage, PiecePolicy};
use crate::overlay::verify::{PieceOutcome, PieceVerifier};
use js_sys::{Array, Object, Reflect, Uint8Array};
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

#[wasm_bindgen]
pub struct WasmOverlayProtocol {
    policy: PiecePolicy,
}

#[wasm_bindgen]
impl WasmOverlayProtocol {
    #[wasm_bindgen(constructor)]
    pub fn new(
        job_id: String,
        total_length: u64,
        piece_length: u64,
        max_block_length: u32,
    ) -> Result<WasmOverlayProtocol, JsValue> {
        let layout = PieceLayout::new(piece_length, total_length)
            .map_err(|error| JsValue::from_str(&format!("invalid piece layout: {error:?}")))?;

        Ok(WasmOverlayProtocol {
            policy: PiecePolicy {
                job_id,
                layout,
                max_block_length,
            },
        })
    }

    #[wasm_bindgen]
    pub fn encode_request(
        &self,
        message_id: &str,
        piece: u32,
        offset: u32,
        length: u32,
    ) -> Result<Vec<u8>, JsValue> {
        let envelope = Envelope {
            job_id: self.policy.job_id.clone(),
            message_id: message_id.to_string(),
            message: OverlayMessage::Request {
                piece,
                offset,
                length,
            },
        };
        self.validate_and_encode(envelope)
    }

    #[wasm_bindgen]
    pub fn encode_block(
        &self,
        message_id: &str,
        piece: u32,
        offset: u32,
        data: &[u8],
    ) -> Result<Vec<u8>, JsValue> {
        let envelope = Envelope {
            job_id: self.policy.job_id.clone(),
            message_id: message_id.to_string(),
            message: OverlayMessage::Block {
                piece,
                offset,
                data: data.to_vec(),
            },
        };
        self.validate_and_encode(envelope)
    }

    #[wasm_bindgen]
    pub fn decode_and_validate(&self, bytes: &[u8]) -> Result<JsValue, JsValue> {
        let envelope = Envelope::decode(bytes)
            .map_err(|error| JsValue::from_str(&format!("overlay decode failed: {error:?}")))?;
        self.policy.validate(&envelope).map_err(|error| {
            JsValue::from_str(&format!("overlay policy validation failed: {error:?}"))
        })?;
        envelope_to_js(envelope)
    }
}

impl WasmOverlayProtocol {
    fn validate_and_encode(&self, envelope: Envelope) -> Result<Vec<u8>, JsValue> {
        self.policy.validate(&envelope).map_err(|error| {
            JsValue::from_str(&format!("overlay policy validation failed: {error:?}"))
        })?;
        Ok(envelope.encode())
    }
}

fn envelope_to_js(envelope: Envelope) -> Result<JsValue, JsValue> {
    let obj = Object::new();
    set_str(&obj, "jobId", &envelope.job_id)?;
    set_str(&obj, "messageId", &envelope.message_id)?;

    match envelope.message {
        OverlayMessage::Bitfield(bitfield) => {
            set_str(&obj, "type", "bitfield")?;
            set_u32(&obj, "pieceCount", bitfield.len() as u32)?;
            let bytes = bitfield.to_bytes();
            set_value(&obj, "data", Uint8Array::from(bytes.as_slice()).into())?;
        }
        OverlayMessage::Have { piece } => {
            set_str(&obj, "type", "have")?;
            set_u32(&obj, "piece", piece)?;
        }
        OverlayMessage::Want { pieces } => {
            set_str(&obj, "type", "want")?;
            let arr = Array::new();
            for piece in pieces {
                arr.push(&JsValue::from_f64(piece as f64));
            }
            set_value(&obj, "pieces", arr.into())?;
        }
        OverlayMessage::Request {
            piece,
            offset,
            length,
        } => {
            set_str(&obj, "type", "request")?;
            set_u32(&obj, "piece", piece)?;
            set_u32(&obj, "offset", offset)?;
            set_u32(&obj, "length", length)?;
        }
        OverlayMessage::Block {
            piece,
            offset,
            data,
        } => {
            set_str(&obj, "type", "block")?;
            set_u32(&obj, "piece", piece)?;
            set_u32(&obj, "offset", offset)?;
            set_value(&obj, "data", Uint8Array::from(data.as_slice()).into())?;
        }
        OverlayMessage::Cancel {
            piece,
            offset,
            length,
        } => {
            set_str(&obj, "type", "cancel")?;
            set_u32(&obj, "piece", piece)?;
            set_u32(&obj, "offset", offset)?;
            set_u32(&obj, "length", length)?;
        }
        OverlayMessage::Error { code, message } => {
            set_str(&obj, "type", "error")?;
            set_str(&obj, "code", &code)?;
            set_str(&obj, "message", &message)?;
        }
    }

    Ok(obj.into())
}

fn set_str(obj: &Object, key: &str, value: &str) -> Result<(), JsValue> {
    set_value(obj, key, JsValue::from_str(value))
}

fn set_u32(obj: &Object, key: &str, value: u32) -> Result<(), JsValue> {
    set_value(obj, key, JsValue::from_f64(value as f64))
}

fn set_value(obj: &Object, key: &str, value: JsValue) -> Result<(), JsValue> {
    Reflect::set(obj, &JsValue::from_str(key), &value).map(|_| ())
}
