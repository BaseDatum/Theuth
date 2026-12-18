// RPC trait methods take multiple optional filter/update parameters plus connection extensions.
#![allow(clippy::too_many_arguments)]

//! Web archive RPC methods owned by the `artifact` plugin (design doc 252 §6.5, §8.2–§8.3).

use jsonrpsee::Extensions;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::proc_macros::rpc;
use rpc_core::{Server, failed, owner, send};
use webarchive::{CaptureInput, CaptureSource, RequestedFormats};

use super::store::{
    CaptureSummary, ListFilter, StoreCaptureParams, UpdateParams, WebArchiveDetail,
    WebArchiveFormatPayload, WebArchiveListItem, WebArchiveListResult, capture_and_store,
    delete_archive, get_archive, list_archives, read_format, update_archive,
};
use crate::GetStores;
use crate::rpc_support::artifact;

/// Web archive RPC methods owned by `artifact`.
#[rpc_core_macros::rpc_descriptors(owner = "artifact", descriptors = rpc_descriptors, audience = "owner")]
#[rpc(server, client)]
pub trait ArtifactWebArchiveApi {
    /// List and search saved web archives from the replicated index and engine-local FTS5.
    #[method(name = "web_archive_list", with_extensions)]
    async fn web_archive_list(
        &self,
        query: Option<String>,
        tags: Option<Vec<String>>,
        site: Option<String>,
        later: Option<bool>,
        unread: Option<bool>,
        status: Option<String>,
        project: Option<String>,
        offline_only: Option<bool>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> RpcResult<WebArchiveListResult>;

    /// Get full web archive detail, snapshot history, and latest/selected manifest.
    #[method(name = "web_archive_get", with_extensions)]
    async fn web_archive_get(
        &self,
        archive_id: String,
        snapshot_id: Option<String>,
    ) -> RpcResult<WebArchiveDetail>;

    /// Read one archived format (`reader_md`, `reader_html`, `page_html`, `shot`, `thumb`, `pdf`, `image`)
    /// from local blobs or mesh peers (never touches the live internet).
    #[method(name = "web_archive_read_format", with_extensions)]
    async fn web_archive_read_format(
        &self,
        archive_id: String,
        format: String,
        snapshot_id: Option<String>,
    ) -> RpcResult<WebArchiveFormatPayload>;

    /// Capture or re-archive a URL directly from the UI (Library "+ Archive a URL" or viewer "Re-archive").
    #[method(name = "web_archive_capture", with_extensions)]
    async fn web_archive_capture(
        &self,
        url: String,
        later: Option<bool>,
        tags: Option<Vec<String>>,
        note: Option<String>,
        force: Option<bool>,
        formats: Option<Vec<String>>,
    ) -> RpcResult<CaptureSummary>;

    /// Update mutable web archive metadata (`later`, `read`, `tags_add`, `tags_remove`, `note`, `offline_pin`).
    #[method(name = "web_archive_update", with_extensions)]
    async fn web_archive_update(
        &self,
        archive_id: String,
        later: Option<bool>,
        read: Option<bool>,
        tags_add: Option<Vec<String>>,
        tags_remove: Option<Vec<String>>,
        note: Option<String>,
        offline_pin: Option<bool>,
    ) -> RpcResult<WebArchiveListItem>;

    /// Delete one snapshot or an entire web archive (tombstoned in the replica).
    #[method(name = "web_archive_delete", with_extensions)]
    async fn web_archive_delete(
        &self,
        archive_id: String,
        snapshot_id: Option<String>,
    ) -> RpcResult<bool>;
}

#[async_trait]
impl ArtifactWebArchiveApiServer for Server {
    async fn web_archive_list(
        &self,
        ext: &Extensions,
        query: Option<String>,
        tags: Option<Vec<String>>,
        site: Option<String>,
        later: Option<bool>,
        unread: Option<bool>,
        status: Option<String>,
        project: Option<String>,
        offline_only: Option<bool>,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> RpcResult<WebArchiveListResult> {
        owner(ext)?;
        let stores = send(&artifact()?, GetStores).await?;
        list_archives(
            stores.durable(),
            ListFilter {
                query,
                tags: tags.unwrap_or_default(),
                site,
                later,
                unread,
                status,
                project,
                since: None,
                until: None,
                offline_only: offline_only.unwrap_or(false),
                limit: limit.unwrap_or(100),
                offset: offset.unwrap_or(0),
            },
        )
        .await
        .map_err(|e| failed(format!("{e:#}")))
    }

    async fn web_archive_get(
        &self,
        ext: &Extensions,
        archive_id: String,
        snapshot_id: Option<String>,
    ) -> RpcResult<WebArchiveDetail> {
        owner(ext)?;
        let stores = send(&artifact()?, GetStores).await?;
        get_archive(stores.durable(), &archive_id, snapshot_id.as_deref())
            .await
            .map_err(|e| failed(format!("{e:#}")))
    }

    async fn web_archive_read_format(
        &self,
        ext: &Extensions,
        archive_id: String,
        format: String,
        snapshot_id: Option<String>,
    ) -> RpcResult<WebArchiveFormatPayload> {
        owner(ext)?;
        let stores = send(&artifact()?, GetStores).await?;
        read_format(
            stores.durable(),
            &archive_id,
            &format,
            snapshot_id.as_deref(),
        )
        .await
        .map_err(|e| failed(format!("{e:#}")))
    }

    async fn web_archive_capture(
        &self,
        ext: &Extensions,
        url: String,
        later: Option<bool>,
        tags: Option<Vec<String>>,
        note: Option<String>,
        force: Option<bool>,
        formats: Option<Vec<String>>,
    ) -> RpcResult<CaptureSummary> {
        owner(ext)?;
        let stores = send(&artifact()?, GetStores).await?;
        let params = StoreCaptureParams {
            session: None,
            call_id: format!("webarchive-ui-{}", uuid::Uuid::now_v7()),
            source: CaptureSource::Url,
            formats: RequestedFormats::from_names(formats.as_deref()),
            later: later.unwrap_or(false),
            tags: tags.unwrap_or_default(),
            note,
            project: None,
            signed_in: None,
            force: force.unwrap_or(false),
            restricted: false,
        };
        tools::egress::scope(
            true,
            capture_and_store(
                &stores,
                CaptureInput::Url {
                    url,
                    prefetched: None,
                },
                params,
                None,
            ),
        )
        .await
        .map_err(|e| failed(format!("{e:#}")))
    }

    async fn web_archive_update(
        &self,
        ext: &Extensions,
        archive_id: String,
        later: Option<bool>,
        read: Option<bool>,
        tags_add: Option<Vec<String>>,
        tags_remove: Option<Vec<String>>,
        note: Option<String>,
        offline_pin: Option<bool>,
    ) -> RpcResult<WebArchiveListItem> {
        owner(ext)?;
        let stores = send(&artifact()?, GetStores).await?;
        update_archive(
            stores.durable(),
            &archive_id,
            UpdateParams {
                later,
                read,
                tags_add: tags_add.unwrap_or_default(),
                tags_remove: tags_remove.unwrap_or_default(),
                note,
                project: None,
                offline_pin,
            },
        )
        .await
        .map_err(|e| failed(format!("{e:#}")))
    }

    async fn web_archive_delete(
        &self,
        ext: &Extensions,
        archive_id: String,
        snapshot_id: Option<String>,
    ) -> RpcResult<bool> {
        owner(ext)?;
        let stores = send(&artifact()?, GetStores).await?;
        delete_archive(stores.durable(), &archive_id, snapshot_id.as_deref())
            .await
            .map_err(|e| failed(format!("{e:#}")))
    }
}

pub(crate) fn rpc_module(server: rpc_core::Server) -> rpc_core::DescribedModule {
    rpc_core::DescribedModule::new(
        ArtifactWebArchiveApiServer::into_rpc(server),
        rpc_descriptors(),
    )
    .expect("artifact webarchive RPC descriptors")
}
