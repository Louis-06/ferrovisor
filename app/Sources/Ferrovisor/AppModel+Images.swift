import FerrovisorKit
import Foundation

extension AppModel {
    /// Relit le catalogue (état du cache) et garde un choix valide.
    func loadImageCatalog() async {
        let list = await service.imageCatalog()
        draft.catalog = list
        if ImageCatalogLogic.image(id: draft.catalogId, in: list) == nil {
            draft.catalogId = list.first?.id
        }
        draft.diskGiB = ImageCatalogLogic.clampedDisk(
            draft.diskGiB, for: ImageCatalogLogic.image(id: draft.catalogId, in: list))
    }

    /// Télécharge l'image dans le cache (progression dans le brouillon, annulation par le jeton).
    func downloadImage(_ id: String) async throws {
        let token = CancelToken()
        draft.downloadToken = token
        draft.download = DownloadProgress(phase: .connecting, done: 0, total: 0)
        defer {
            draft.downloadToken = nil
            draft.download = nil
        }
        let draft = self.draft
        _ = try await service.fetchImage(id, cancel: token) { p in
            Task { @MainActor in draft.download = p }
        }
        await loadImageCatalog()
    }

    /// Retire une image du cache (fichier complet, partiel ou inutilisable).
    func removeCachedImage(_ id: String) async {
        do {
            _ = try await service.removeImage(id)
        } catch {
            draft.error = message(for: error)
        }
        await loadImageCatalog()
    }
}
