// Powermove notice: Linux host-call panic guard (P-PANIC). Keep setjmp and
// its callback in the same live C frame, with the target libc's jmp_buf.
#include <setjmp.h>
#include <stdint.h>

struct pm_fx_guard {
    jmp_buf *env;
    int32_t code;
};

int32_t pm_fx_guarded_call(int32_t (*function)(void *), void *context,
                           struct pm_fx_guard *guard) {
    jmp_buf env;
    guard->env = &env;
    if (setjmp(env) == 0)
        return function(context);
    return guard->code;
}

_Noreturn void pm_fx_unwind(struct pm_fx_guard *guard, int32_t code) {
    guard->code = code;
    longjmp(*guard->env, 1);
}
