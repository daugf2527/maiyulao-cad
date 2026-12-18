/* Optional offline oracle. dwgread JSON omits decoded VERTEX_2D widths. */
#include <math.h>
#include <stdio.h>
#include <dwg.h>

int main(int argc, char **argv) {
    Dwg_Data doc = {0};
    if (argc != 2 || dwg_read_file(argv[1], &doc) >= DWG_ERR_CRITICAL)
        return 2;
    for (unsigned i = 0; i < doc.num_objects; ++i) {
        const Dwg_Object *obj = &doc.object[i];
        if (obj->fixedtype != DWG_TYPE_VERTEX_2D)
            continue;
        const Dwg_Entity_VERTEX_2D *v = obj->tio.entity->tio.VERTEX_2D;
        if (!isfinite(v->start_width) || !isfinite(v->end_width))
            return 3;
        printf("[%llu,%.17g,%.17g]\n", (unsigned long long)obj->handle.value,
               v->start_width, v->end_width);
    }
    dwg_free(&doc);
    return fflush(stdout) == 0 && !ferror(stdout) ? 0 : 4;
}
