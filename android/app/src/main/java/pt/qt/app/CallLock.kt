package pt.qt.app

/**
 * O bloqueio da app durante as chamadas (1.2.0), igual nas duas apps. Com o bloqueio ativo, durante
 * uma chamada so se veem os controlos dela, e a app bloqueia no fim de qualquer chamada (a dois ou
 * de grupo, atendida ou nao).
 */
object CallLock {
    /** So os controlos da chamada: sem minimizar, sem a lista de contactos e sem conversas. */
    fun onlyControls(lockEnabled: Boolean, inCall: Boolean): Boolean = lockEnabled && inCall

    /** Acabou uma chamada: bloquear? Com outra a decorrer ou a tocar, bloqueia no fim dessa. */
    fun lockAtEnd(lockEnabled: Boolean, locked: Boolean, otherCall: Boolean): Boolean =
        lockEnabled && !locked && !otherCall
}

/** Passou um dia desde `last` (ms)? Com o relogio atrasado conta como passado. */
fun dayPassed(last: Long, now: Long): Boolean = last <= 0L || now < last || now - last >= 24L * 3600 * 1000
