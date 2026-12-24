import Foundation

/// O bloqueio da app durante as chamadas (1.2.0), igual nas duas apps. Com o bloqueio ativo, durante
/// uma chamada so se veem os controlos dela, e a app bloqueia no fim de qualquer chamada (a dois ou
/// de grupo, atendida ou nao).
enum CallLock {
    /// So os controlos da chamada: sem minimizar, sem a lista de contactos e sem conversas.
    static func onlyControls(lockEnabled: Bool, inCall: Bool) -> Bool { lockEnabled && inCall }

    /// Acabou uma chamada: bloquear? Com outra a decorrer ou a tocar, bloqueia no fim dessa.
    static func lockAtEnd(lockEnabled: Bool, locked: Bool, otherCall: Bool) -> Bool {
        lockEnabled && !locked && !otherCall
    }
}

/// Passou um dia desde `last` (ms)? Com o relogio atrasado conta como passado.
func dayPassed(last: Int64, now: Int64) -> Bool { last <= 0 || now < last || now - last >= 24 * 3600 * 1000 }
