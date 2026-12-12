// Index one sanitized translation unit inside the adapter's read-only sandbox.
// The driver name supplies Clang's language and toolchain defaults. No compiler
// executable, build command or project-provided plugin is launched.
#include <clang-c/Index.h>

#include <iostream>
#include <string>
#include <vector>

namespace {
std::string text(CXString value) {
    const auto *s = clang_getCString(value);
    std::string copy = s ? s : "";
    clang_disposeString(value);
    return copy;
}

// Five NUL-terminated fields. Paths may contain whitespace and newlines.
void write_record(char kind, const char *usr, const std::string &path, unsigned row, unsigned column) {
    std::cout << kind << '\0' << usr << '\0' << path << '\0'
              << row << '\0' << column << '\0';
}

struct Query {
    std::string name;
    bool failed = false;

    void emit(char kind, const CXIdxEntityInfo *entity, CXIdxLoc loc) {
        // Name is only a stream filter. The adapter joins on USR and declaration sites.
        if (!entity || !entity->name || name != entity->name) return;
        CXFile file = nullptr;
        unsigned row = 0, column = 0;
        clang_indexLoc_getFileLocation(loc, nullptr, &file, &row, &column, nullptr);
        if (!file) return;
        auto path = text(clang_getFileName(file));
        if (path.compare(0, 6, "/work/") != 0) return;
        if (!entity->USR || !*entity->USR || !row || !column) {
            failed = true;
            std::cerr << "Clang returned an incomplete symbol identity or location";
            return;
        }
        write_record(kind, entity->USR, path, row, column);
    }
};

void diagnostic(CXClientData data, CXDiagnosticSet diagnostics, void *) {
    auto &query = *static_cast<Query *>(data);
    for (unsigned i = 0; i < clang_getNumDiagnosticsInSet(diagnostics); ++i) {
        auto d = clang_getDiagnosticInSet(diagnostics, i);
        if (clang_getDiagnosticSeverity(d) >= CXDiagnostic_Error && !query.failed) {
            query.failed = true;
            std::cerr << text(clang_formatDiagnostic(d, clang_defaultDiagnosticDisplayOptions()));
        }
        clang_disposeDiagnostic(d);
    }
}
} // namespace

int main(int argc, const char **argv) {
    if (argc < 3) return 2;
    Query query{argv[1]};
    IndexerCallbacks callbacks{};
    callbacks.diagnostic = diagnostic;
    callbacks.ppIncludedFile = [](CXClientData, const CXIdxIncludedFileInfo *include) -> CXIdxClientFile {
        if (include->file) {
            auto path = text(clang_getFileName(include->file));
            if (path.compare(0, 6, "/work/") == 0)
                write_record('I', "", path, 0, 0);
        }
        return nullptr;
    };
    callbacks.indexDeclaration = [](CXClientData data, const CXIdxDeclInfo *d) {
        if (!d->isImplicit)
            static_cast<Query *>(data)->emit(d->isDefinition ? 'F' : 'D', d->entityInfo, d->loc);
    };
    callbacks.indexEntityReference = [](CXClientData data, const CXIdxEntityRefInfo *r) {
        auto &query = *static_cast<Query *>(data);
        if (!r->referencedEntity || !r->referencedEntity->name || query.name != r->referencedEntity->name) return;
        // Dependent calls produce one candidate per overload followed by
        // concrete bindings for instantiated templates at the same site.
        auto cursor = clang_getCursorReferenced(r->cursor);
        if (clang_getNumOverloadedDecls(cursor)) return;
        query.emit('R', r->referencedEntity, r->loc);
    };

    std::vector<const char *> args{"/usr/bin/clang++", "-resource-dir", SIRIUS_CLANG_RESOURCES};
    args.insert(args.end(), argv + 2, argv + argc);
    auto index = clang_createIndex(0, 0);
    auto action = clang_IndexAction_create(index);
    const unsigned options = CXIndexOpt_IndexFunctionLocalSymbols | CXIndexOpt_IndexImplicitTemplateInstantiations;
    int rc = clang_indexSourceFileFullArgv(action, &query, &callbacks, sizeof(callbacks),
                                           options, nullptr, args.data(), args.size(),
                                           nullptr, 0, nullptr, 0);
    clang_IndexAction_dispose(action);
    clang_disposeIndex(index);
    if (rc || query.failed) return 1;
    std::cout << "OK" << '\0' << std::flush;
    return std::cout ? 0 : 1;
}
