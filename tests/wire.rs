//! What the plugin sends to Open CAD Studio must survive the plugin link,
//! which is `bincode`: fields are read by position, so none may be left out.

use ocs_plugin_api::host::codec::entities::RasterImage;
use ocs_plugin_api::host::codec::{EntityType, Vector3};

#[test]
fn a_new_image_survives_the_plugin_link() {
    let image = RasterImage::new("a.tif", Vector3::new(1.0, 2.0, 0.0), 16.0, 16.0);
    let bytes = bincode::serialize(&EntityType::RasterImage(image)).unwrap();
    let back: EntityType = bincode::deserialize(&bytes).expect("the host must be able to read it");
    assert!(matches!(back, EntityType::RasterImage(i) if i.file_path == "a.tif"));
}
