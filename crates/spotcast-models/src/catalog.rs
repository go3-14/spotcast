//! Where each model file comes from. Every URL names one commit of its Hugging Face
//! repository, never a branch, and carries the expected size and SHA-256.
//!
//! ClipVitB32: https://huggingface.co/Xenova/clip-vit-base-patch32 (MIT)
//! Siglip2B16: https://huggingface.co/onnx-community/siglip2-base-patch16-224-ONNX (Apache-2.0)

use crate::{PassageModel, PhotoModel, Precision};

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

// The three text models. Each name is a Hugging Face repository (Xenova conversions of
// the upstream models, which are MIT or Apache-2.0 licensed) pinned to one commit.
// `model.onnx` is full precision and `model_int8.onnx` is quantised.

pub(crate) fn passage_dir_name(model: PassageModel) -> &'static str {
    match model {
        PassageModel::MiniLmL6 => "all-minilm-l6-v2",
        PassageModel::BgeSmallEn => "bge-small-en-v1.5",
        PassageModel::MultilingualE5Small => "multilingual-e5-small",
    }
}

pub(crate) fn passage_file(model: PassageModel, precision: Precision) -> RemoteFile {
    match (model, precision) {
        (PassageModel::MiniLmL6, Precision::Full) => MINILM,
        (PassageModel::MiniLmL6, Precision::Int8) => MINILM_INT8,
        (PassageModel::BgeSmallEn, Precision::Full) => BGE,
        (PassageModel::BgeSmallEn, Precision::Int8) => BGE_INT8,
        (PassageModel::MultilingualE5Small, Precision::Full) => E5,
        (PassageModel::MultilingualE5Small, Precision::Int8) => E5_INT8,
    }
}

pub(crate) fn passage_tokenizer(model: PassageModel) -> RemoteFile {
    match model {
        PassageModel::MiniLmL6 => MINILM_TOKENIZER,
        PassageModel::BgeSmallEn => BGE_TOKENIZER,
        PassageModel::MultilingualE5Small => E5_TOKENIZER,
    }
}

// Xenova/all-MiniLM-L6-v2 at 751bff37182d3f1213fa05d7196b954e230abad9
const MINILM: RemoteFile = RemoteFile {
    name: "model.onnx",
    url: "https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/751bff37182d3f1213fa05d7196b954e230abad9/onnx/model.onnx",
    sha256: "759c3cd2b7fe7e93933ad23c4c9181b7396442a2ed746ec7c1d46192c469c46e",
    size: 90_387_606,
};
const MINILM_INT8: RemoteFile = RemoteFile {
    name: "model_int8.onnx",
    url: "https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/751bff37182d3f1213fa05d7196b954e230abad9/onnx/model_int8.onnx",
    sha256: "afdb6f1a0e45b715d0bb9b11772f032c399babd23bfc31fed1c170afc848bdb1",
    size: 22_972_370,
};
const MINILM_TOKENIZER: RemoteFile = RemoteFile {
    name: "tokenizer.json",
    url: "https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/751bff37182d3f1213fa05d7196b954e230abad9/tokenizer.json",
    sha256: "da0e79933b9ed51798a3ae27893d3c5fa4a201126cef75586296df9b4d2c62a0",
    size: 711_661,
};

// Xenova/bge-small-en-v1.5 at ea104dacec62c0de699686887e3f920caeb4f3e3
const BGE: RemoteFile = RemoteFile {
    name: "model.onnx",
    url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/ea104dacec62c0de699686887e3f920caeb4f3e3/onnx/model.onnx",
    sha256: "828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35",
    size: 133_093_490,
};
const BGE_INT8: RemoteFile = RemoteFile {
    name: "model_int8.onnx",
    url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/ea104dacec62c0de699686887e3f920caeb4f3e3/onnx/model_int8.onnx",
    sha256: "bf64d05457cb391fa88d045faf5927a15ea36d96228ddf23ea970087afdc1197",
    size: 33_760_831,
};
const BGE_TOKENIZER: RemoteFile = RemoteFile {
    name: "tokenizer.json",
    url: "https://huggingface.co/Xenova/bge-small-en-v1.5/resolve/ea104dacec62c0de699686887e3f920caeb4f3e3/tokenizer.json",
    sha256: "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
    size: 711_396,
};

// Xenova/multilingual-e5-small at 761b726dd34fb83930e26aab4e9ac3899aa1fa78
const E5: RemoteFile = RemoteFile {
    name: "model.onnx",
    url: "https://huggingface.co/Xenova/multilingual-e5-small/resolve/761b726dd34fb83930e26aab4e9ac3899aa1fa78/onnx/model.onnx",
    sha256: "4aa845c27760e06e9a686b9d8b5d440eae4b6612cd09e5b522b716d3941f77ff",
    size: 470_268_533,
};
const E5_INT8: RemoteFile = RemoteFile {
    name: "model_int8.onnx",
    url: "https://huggingface.co/Xenova/multilingual-e5-small/resolve/761b726dd34fb83930e26aab4e9ac3899aa1fa78/onnx/model_int8.onnx",
    sha256: "4d24e2bc01a447951524466ef533e52944bf48509e6552810bcee1a2711cb02c",
    size: 118_054_593,
};
const E5_TOKENIZER: RemoteFile = RemoteFile {
    name: "tokenizer.json",
    url: "https://huggingface.co/Xenova/multilingual-e5-small/resolve/761b726dd34fb83930e26aab4e9ac3899aa1fa78/tokenizer.json",
    sha256: "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
    size: 17_082_730,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passage_entries_are_well_formed() {
        let models = [
            PassageModel::MiniLmL6,
            PassageModel::BgeSmallEn,
            PassageModel::MultilingualE5Small,
        ];
        for model in models {
            let mut names = Vec::new();
            for precision in [Precision::Full, Precision::Int8] {
                let file = passage_file(model, precision);
                names.push(file.name);
                check(&file);
            }
            let tokenizer = passage_tokenizer(model);
            check(&tokenizer);
            names.push(tokenizer.name);
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), 3, "file names within one model must differ");
        }
    }

    fn check(file: &RemoteFile) {
        assert!(
            file.url.starts_with("https://huggingface.co/"),
            "{}",
            file.url
        );
        // Pinned to a commit: a 40-character hex id between /resolve/ and the file.
        let rest = file
            .url
            .split("/resolve/")
            .nth(1)
            .expect("no /resolve/ in URL");
        let commit = rest.split('/').next().unwrap_or_default();
        assert_eq!(commit.len(), 40, "URL must name a commit: {}", file.url);
        assert!(commit.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(file.sha256.len(), 64, "{}", file.name);
        assert!(file.sha256.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(file.size > 0);
    }
}
