//! The Tokio files work with `switchy_async::io` whichever backend it selected (its traits are
//! its own under the simulator).

#![cfg(all(feature = "async", feature = "tokio", not(feature = "simulator")))]
#![allow(clippy::unwrap_used)]

use switchy_async::io::{AsyncReadExt as _, AsyncSeekExt as _, AsyncWriteExt as _, BufWriter};

#[tokio::test]
async fn tokio_files_take_switchy_async_buffers_and_seeks() {
    let dir = std::env::temp_dir().join(format!("switchy-fs-backend-io-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("file");
    let file = switchy_fs::unsync::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .await
        .unwrap();
    let mut writer = BufWriter::new(file);
    writer.write_all(b"hello world").await.unwrap();
    writer.seek(std::io::SeekFrom::Start(6)).await.unwrap();
    writer.write_all(b"there").await.unwrap();
    writer.flush().await.unwrap();
    drop(writer);

    let mut file = switchy_fs::unsync::OpenOptions::new()
        .read(true)
        .open(&path)
        .await
        .unwrap();
    let mut contents = String::new();
    file.read_to_string(&mut contents).await.unwrap();
    assert_eq!(contents, "hello there");
    std::fs::remove_dir_all(&dir).unwrap();
}
