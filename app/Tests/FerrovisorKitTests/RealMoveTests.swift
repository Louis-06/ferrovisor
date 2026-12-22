import Foundation
import Testing

@testable import FerrovisorKit

/// Essai réel (ignoré par défaut) du déplacement d'une carte par la même chaîne que l'éditeur de
/// topologie : règles (`topologyDropAction`) puis `VmService.setNicNetwork`.
///
///     FV_HOME=… FV_REAL_MOVE_VM=<clone> FV_REAL_MOVE_TO=<réseau> swift test --filter RealMove
///
/// `FV_REAL_MOVE_EXPECT=refused` : la VM est en marche, le refus est attendu et rien ne change.
@Suite struct RealMoveTests {
    static let vmName = ProcessInfo.processInfo.environment["FV_REAL_MOVE_VM"]

    @Test(.enabled(if: RealMoveTests.vmName != nil))
    func deplacerLaCarte() async throws {
        let env = ProcessInfo.processInfo.environment
        let name = try #require(env["FV_REAL_MOVE_VM"])
        let target = try #require(env["FV_REAL_MOVE_TO"])
        let service = VmService()
        let info = try #require(try await service.list().first { $0.name == name })
        let vm = TopoVm(name: info.name, state: info.state)
        let nics = try await service.vmNics(name)
        let networks = try await service.networks()
        let helper = await service.netHelperStatus().ready
        let tunnels = try await service.tunnels(vm: name)
        let node = topologyBuild(
            input: TopologyInput(
                networks: networks, vms: [vm], nics: [name: nics], stats: [:], interfaces: [], tunnels: [name: tunnels],
                forwards: [], helperReady: helper)
        ).node(topologyNetworkId(name: target))
        let r = topologyDropAction(
            vm: vm, nics: nics, existing: 0, dropNode: node, networks: networks, tunnels: tunnels, helperReady: helper)
        print("VERDICT", r.drop, r.verdict)
        if env["FV_REAL_MOVE_EXPECT"] == "refused" {
            guard case .refused(let msg) = r.drop else { Issue.record("refus attendu, obtenu \(r.drop)"); return }
            print("REFUS:", msg)
            #expect(try await service.vmNics(name).first?.network == nics.first?.network)
            return
        }
        guard case .move(let v, let index, let to) = r.drop else { Issue.record("déplacement attendu : \(r.drop)"); return }
        try await service.setNicNetwork(v, index: index, network: to)
        let after = try await service.vmNics(name)
        #expect(after.first { $0.index == index }?.network == target)
        print("DÉPLACÉE:", topologyMoveDone(vm: v, nic: nics[0], to: to), r.verdict.notes)
    }
}
