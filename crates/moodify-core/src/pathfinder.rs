use crate::client::ApiClient;
use crate::error::SpotifyError;
use serde_json::{json, Value};
use rustify_proto::endpoints::*;
use rustify_proto::graphql;

#[derive(Clone)]
pub struct Pathfinder {
    api: ApiClient,
}

impl Pathfinder {
    pub fn new(api: ApiClient) -> Self {
        Self { api }
    }

    /// POST /pathfinder/v2/query with a persisted query definition.
    pub async fn query(
        &self,
        operation_name: &str,
        sha256_hash: &str,
        variables: Value,
    ) -> Result<Value, SpotifyError> {
        let url = format!("{API_PARTNER_BASE}{PATH_PATHFINDER_V2_QUERY}");
        let body = json!({
            "variables": variables,
            "operationName": operation_name,
            "extensions": {
                "persistedQuery": { "version": 1, "sha256Hash": sha256_hash }
            }
        });
        self.api.post_json(&url, &body).await
    }

    /// Runs a persisted operation from the extracted web-player definitions.
    /// Returns an error if the response contains a GraphQL `errors` array.
    pub async fn web(&self, name: &str, variables: Value) -> Result<Value, SpotifyError> {
        let def = rustify_proto::web_graphql::find(name).ok_or_else(|| SpotifyError::Status {
            status: 0,
            body: format!("unknown web GraphQL operation: {name}"),
        })?;
        let v = self.query(def.name, def.hash, variables).await?;
        ensure_no_errors(&v)?;
        Ok(v)
    }

    async fn persisted(&self, name: &str, variables: Value) -> Result<Value, SpotifyError> {
        let def = graphql::find(name).ok_or_else(|| SpotifyError::Status {
            status: 0,
            body: format!("unknown GraphQL query: {name}"),
        })?;
        self.query(def.name, def.hash, variables).await
    }

    /// `[verified]` getTrack query: variables `{ "uri": "spotify:track:<id>" }`.
    pub async fn get_track(&self, uri: &str) -> Result<Value, SpotifyError> {
        self.persisted("getTrack", json!({ "uri": uri })).await
    }

    /// `[verified]` home query with desktop variables.
    pub async fn home(&self, facet: &str, time_zone: &str) -> Result<Value, SpotifyError> {
        self.persisted(
            "home",
            json!({
                "includeHomeChapterVideoCards": false,
                "homeEndUserIntegration": "INTEGRATION_DESKTOP",
                "timeZone": time_zone,
                "sp_t": "",
                "facet": facet,
                "sectionItemsLimit": 10,
                "includeEpisodeContentRatingsV2": false
            }),
        )
        .await
    }

    /// `[verified]` browseAll query for browse category tiles.
    pub async fn browse_all(&self) -> Result<Value, SpotifyError> {
        self.persisted(
            "browseAll",
            json!({
                "pagePagination": { "offset": 0, "limit": 10 },
                "sectionPagination": { "offset": 0, "limit": 99 },
                "browseEndUserIntegration": "INTEGRATION_DESKTOP"
            }),
        )
        .await
    }

    /// `[verified]` searchDesktop query.
    pub async fn search_desktop(&self, search_term: &str) -> Result<Value, SpotifyError> {
        self.persisted(
            "searchDesktop",
            json!({
                "searchTerm": search_term,
                "offset": 0,
                "limit": 30,
                "numberOfTopResults": 5,
                "includeAudiobooks": true,
                "includeArtistHasConcertsField": false,
                "includePreReleases": true,
                "includeAlbumPreReleases": false,
                "includeAuthors": true,
                "includeEpisodeContentRatingsV2": false,
                "isPrefix": null,
                "sectionFilters": ["GENERIC"],
                "clientFeatures": []
            }),
        )
        .await
    }

    /// `[verified]` getAlbum query.
    pub async fn get_album(&self, uri: &str) -> Result<Value, SpotifyError> {
        self.persisted(
            "getAlbum",
            json!({ "uri": uri, "locale": "", "offset": 0, "limit": 50 }),
        )
        .await
    }

    /// `[verified]` queryArtistDiscographyAll (used to find the earliest release).
    pub async fn artist_discography_all(
        &self,
        uri: &str,
        offset: u64,
        limit: u64,
    ) -> Result<Value, SpotifyError> {
        self.persisted(
            "queryArtistDiscographyAll",
            json!({ "uri": uri, "offset": offset, "limit": limit }),
        )
        .await
    }

    /// `[verified]` queryArtistOverview query.
    pub async fn artist_overview(&self, uri: &str) -> Result<Value, SpotifyError> {
        self.persisted(
            "queryArtistOverview",
            json!({
                "uri": uri,
                "locale": "",
                "preReleaseV2": false,
                "includeMusicVideoPreviews": false
            }),
        )
        .await
    }
}

/// Converts a GraphQL response with non-empty `errors` into a `SpotifyError`.
pub fn ensure_no_errors(v: &Value) -> Result<(), SpotifyError> {
    let Some(errors) = v.get("errors").and_then(|e| e.as_array()) else {
        return Ok(());
    };
    if errors.is_empty() {
        return Ok(());
    }
    let message = errors
        .iter()
        .filter_map(|e| e.get("message").and_then(|m| m.as_str()))
        .collect::<Vec<_>>()
        .join("; ");
    Err(SpotifyError::Status {
        status: 200,
        body: if message.is_empty() {
            format!("GraphQL errors: {errors:?}")
        } else {
            format!("GraphQL errors: {message}")
        },
    })
}
