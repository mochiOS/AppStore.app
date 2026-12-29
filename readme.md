# mochiOS App Store

This repository contains the native mochiOS App Store client. The catalog is
loaded from the public `GET /v1/storefront` API. `mmake preview-appstore` uses
the same live endpoint by default; set `APPSTORE_API_BASE_URL` to use a local
API server instead. The preview requires `curl`.

- [Catalog, installation and interface behavior](docs/storefront.md)
