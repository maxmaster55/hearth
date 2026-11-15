# App catalog

One folder per app under `Apps/`, each with a `docker-compose.yml`. The
layout and the `x-casaos` block are the CasaOS app store's, so
`hearthd --catalog DIR` can also point at a checkout of another catalog in
that format.

Installing an app copies its compose file to the stacks folder as
`<id>/compose.yaml` and runs `docker compose up -d` there. Hearth sets
`PUID`, `PGID`, `TZ` and `AppID` for the file to use.
