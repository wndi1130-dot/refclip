//! RefClip Native Messaging Host library.
//!
//! Chrome 확장에서 X(트위터)와 핀터레스트의 원본 이미지·영상을 원클릭으로 받아
//! 원본 아카이브(`<originals_root>/refclip`)와 모음 폴더(`<collection_root>/<section>`)에
//! 원자적으로 배치한 뒤 `00_모아보기.html` 스튜디오 갤러리를 갱신한다.

pub mod config;
pub mod gallery;
pub mod media;
pub mod naming;
pub mod net;
pub mod pin_resolver;
pub mod protocol;
pub mod store;
pub mod x_resolver;
