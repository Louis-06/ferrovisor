import FerrovisorKit
import Foundation

extension AppModel {
    /// Relit le catalogue (état du cache) et garde un choix valide.
    func loadImageCatalog() async {
        let list = await service.imageCatalog()
        draft.catalog = list
        if imageById(id: draft.catalogId, list: list) == nil {
            draft.catalogId = list.first?.id
        }
        draft.diskGiB = Int(
            imageClampedDisk(wanted: Int64(draft.diskGiB), image: imageById(id: draft.catalogId, list: list)))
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
        // Plus rien à annuler : la création suit.
        draft.downloadToken = nil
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
