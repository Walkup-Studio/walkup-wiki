# Wiki collaboration dependencies

These seven crates and their license come from [AppFlowy-Collab at e59260e](https://github.com/AppFlowy-IO/AppFlowy-Collab/tree/e59260e524f33104b0ddcd6bb8f6218cad0f7e18), the revision previously pinned by the server. The importer lives in the adjacent collab-importer directory.

The collab and collab-plugins manifests use aprender-legacy-codec for their existing little-endian, fixed-width Serde records. Retain the historical frame and storage fixtures when updating this source.
