//! Where each model file comes from. Every URL names one commit of its Hugging Face
//! repository, never a branch, and carries the expected size and SHA-256.
//!
//! ClipVitB32: https://huggingface.co/Xenova/clip-vit-base-patch32 (MIT)
//! Siglip2B16: https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX (Apache-2.0)

use crate::{PhotoModel, Precision};

pub(crate) struct RemoteFile {
    /// File name on disk.
    pub name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

pub(crate) fn dir_name(model: PhotoModel) -> &'static str {
    match model {
        PhotoModel::ClipVitB32 => "clip-vit-b32",
        PhotoModel::Siglip2B16 => "siglip2-b16-224",
    }
}

pub(crate) fn image_file(model: PhotoModel, precision: Precision) -> RemoteFile {
    match (model, precision) {
        (PhotoModel::ClipVitB32, Precision::Full) => CLIP_VISION,
        (PhotoModel::ClipVitB32, Precision::Int8) => CLIP_VISION_INT8,
        (PhotoModel::Siglip2B16, Precision::Full) => SIGLIP_VISION,
        (PhotoModel::Siglip2B16, Precision::Int8) => SIGLIP_VISION_INT8,
    }
}

pub(crate) fn text_file(model: PhotoModel, precision: Precision) -> RemoteFile {
    match (model, precision) {
        (PhotoModel::ClipVitB32, Precision::Full) => CLIP_TEXT,
        (PhotoModel::ClipVitB32, Precision::Int8) => CLIP_TEXT_INT8,
        (PhotoModel::Siglip2B16, Precision::Full) => SIGLIP_TEXT,
        (PhotoModel::Siglip2B16, Precision::Int8) => SIGLIP_TEXT_INT8,
    }
}

pub(crate) fn tokenizer_file(model: PhotoModel) -> RemoteFile {
    match model {
        PhotoModel::ClipVitB32 => CLIP_TOKENIZER,
        PhotoModel::Siglip2B16 => SIGLIP_TOKENIZER,
    }
}

// Xenova/clip-vit-base-patch32 at 6b7c523703ae26e39be4b03774966f8571c7f523
const CLIP_VISION: RemoteFile = RemoteFile {
    name: "vision_model.onnx",
    url: "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/onnx/vision_model.onnx",
    sha256: "fd6e1402a588279d1723c7534d4bcba5bc0b14b47dfab0e46f8c47b8270d7d40",
    size: 351_685_709,
};
const CLIP_VISION_INT8: RemoteFile = RemoteFile {
    name: "vision_model_int8.onnx",
    url: "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/onnx/vision_model_int8.onnx",
    sha256: "0ab0c1b3ace708e539633af1744d5a95247fe4e14d3e08ff197ef82a6cb9bd93",
    size: 88_648_877,
};
const CLIP_TEXT: RemoteFile = RemoteFile {
    name: "text_model.onnx",
    url: "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/onnx/text_model.onnx",
    sha256: "3f6571f5bad13a97c469c1622e1cfc4d9aef78b79fdbfcff804ca357bfada8cc",
    size: 254_058_553,
};
const CLIP_TEXT_INT8: RemoteFile = RemoteFile {
    name: "text_model_int8.onnx",
    url: "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/onnx/text_model_int8.onnx",
    sha256: "18845f2ccc35223bb7fec403383a131154b11ac0918df25cf51986df5efd3a21",
    size: 64_070_791,
};
const CLIP_TOKENIZER: RemoteFile = RemoteFile {
    name: "tokenizer.json",
    url: "https://huggingface.co/Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/tokenizer.json",
    sha256: "f7f3b7af117d467b58374797691a6438d3e6b9e9cef800dfd5dced7f697a90cd",
    size: 2_224_119,
};

// onnx-community/siglip2-base-patch16-224-ONNX at dedd1e35000301332db9d8d769b3c0f9d5af72ad
const SIGLIP_VISION: RemoteFile = RemoteFile {
    name: "vision_model.onnx",
    url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad/onnx/vision_model.onnx",
    sha256: "c0573e3f4140c3a7c4e9cc5912bd6b26a033b46a6a8e8af26cbea262b163bcad",
    size: 371_807_752,
};
const SIGLIP_VISION_INT8: RemoteFile = RemoteFile {
    name: "vision_model_int8.onnx",
    url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad/onnx/vision_model_int8.onnx",
    sha256: "0dd31785a2713f1113ef2272472165c69d580473dae38d7b47568ac587795e70",
    size: 94_553_333,
};
const SIGLIP_TEXT: RemoteFile = RemoteFile {
    name: "text_model.onnx",
    url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad/onnx/text_model.onnx",
    sha256: "baf12d941beabafafb14f7b4adb38dc15be18681b964a84410ec53d9d65e6293",
    size: 1_129_469_657,
};
const SIGLIP_TEXT_INT8: RemoteFile = RemoteFile {
    name: "text_model_int8.onnx",
    url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad/onnx/text_model_int8.onnx",
    sha256: "3a0603d3a00c05a80a6ded4743c16aaac7b1e62cdcc7e362e7ce418659b96400",
    size: 283_438_275,
};
const SIGLIP_TOKENIZER: RemoteFile = RemoteFile {
    name: "tokenizer.json",
    url: "https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX/resolve/dedd1e35000301332db9d8d769b3c0f9d5af72ad/tokenizer.json",
    sha256: "cb9140fae3ac5122c972d37adf83e1248471a38147ad76f8215c8872c6fd8322",
    size: 34_363_039,
};
