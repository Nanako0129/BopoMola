// The fcitx5 addon of 善解 (LINUX-C5 §2.2; docs/spec/linux.md §7): an InputMethodEngine that only converts between fcitx5
// and the C ABI of bopomola-fcitx5-client (the Rust static library that talks to `bopomola-engine --socket`). It computes no
// composition and no candidate: every key, click and poll goes to the client, and its answer is drawn with fcitx5's own
// input panel (client-side preedit when the app supports it, CommonCandidateList for candidates).
//
// One source for fcitx5 5.0.14 (Ubuntu 22.04) to 5.1.x: the old FCITX_ADDON_FACTORY macro (FCITX_ADDON_FACTORY_V2 needs
// 5.1.12), InputMethodEngineV2 (5.0), CommonCandidateList labels (5.0) for the passive row's ⇥ instead of
// CandidateWord::setCustomLabel, and the capability flags read as raw bits on the Rust side (Sensitive is not in 5.0.14's
// header). Signals: none are touched (no signal(), sigaction() or wait() here; the client waits only for the pid it started).
// R2: nothing typed, shown or named is logged.

#include "bopomola_client.h"

#include <fcitx-config/configuration.h>
#include <fcitx-config/enum.h>
#include <fcitx-config/option.h>
#include <fcitx-config/rawconfig.h>
#include <fcitx-utils/event.h>
#include <fcitx-utils/trackableobject.h>
#include <fcitx-utils/unixfd.h>
#include <fcitx/action.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextmanager.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>
#include <fcitx/text.h>
#include <fcitx/userinterface.h>
#include <fcitx/userinterfacemanager.h>

#include <sys/socket.h>

#include <algorithm>
#include <cerrno>
#include <memory>
#include <string>
#include <utility>
#include <vector>

#ifndef BOPOMOLA_SETTINGS_PATH
#define BOPOMOLA_SETTINGS_PATH "/usr/libexec/bopomola/bopomola-settings"
#endif

static_assert(BOPOMOLA_SETTINGS_PATH[0] == '/', "BOPOMOLA_SETTINGS_PATH must be an absolute path");

namespace fcitx {

FCITX_CONFIG_ENUM(BopomolaKeyScheme, Mac, Microsoft, Chewing)

struct BopomolaKeySchemeAnnotation : public NoAnnotation {
    void dumpDescription(RawConfig &config) const {
        config.setValueByPath("Enum/0", "Mac");
        config.setValueByPath("Enum/1", "Microsoft");
        config.setValueByPath("Enum/2", "Chewing");
        config.setValueByPath("EnumI18n/0", "Mac");
        config.setValueByPath("EnumI18n/1", "微軟注音");
        config.setValueByPath("EnumI18n/2", "新酷音");
    }
};

using BopomolaKeySchemeOption = OptionWithAnnotation<BopomolaKeyScheme, BopomolaKeySchemeAnnotation>;

FCITX_CONFIGURATION(
    BopomolaConfig,
    BopomolaKeySchemeOption keyScheme{this, "KeyScheme", "按鍵習慣", BopomolaKeyScheme::Chewing};
    Option<bool> prediction{this, "Prediction", "即時預測", true};
    Option<bool> rerank{this, "Rerank", "語意校正", true};
    Option<bool> candidateVertical{this, "CandidateVertical", "直排候選窗", true};
    ExternalOption openSettings{this, "OpenSettings", "開啟善解設定",
                                BOPOMOLA_SETTINGS_PATH};);

} // namespace fcitx

namespace {

fcitx::BopomolaKeyScheme keySchemeFromU32(uint32_t v) {
    switch (v) {
    case 0:
        return fcitx::BopomolaKeyScheme::Mac;
    case 1:
        return fcitx::BopomolaKeyScheme::Microsoft;
    default:
        return fcitx::BopomolaKeyScheme::Chewing;
    }
}

uint32_t keySchemeToU32(fcitx::BopomolaKeyScheme s) {
    switch (s) {
    case fcitx::BopomolaKeyScheme::Mac:
        return 0;
    case fcitx::BopomolaKeyScheme::Microsoft:
        return 1;
    case fcitx::BopomolaKeyScheme::Chewing:
        return 2;
    }
    return 2;
}

void syncConfigFromQuick(fcitx::BopomolaConfig &cfg, const BopomolaQuickSettings &s) {
    cfg.keyScheme.setValue(keySchemeFromU32(s.key_scheme));
    cfg.prediction.setValue(s.prediction != 0);
    cfg.rerank.setValue(s.rerank != 0);
    cfg.candidateVertical.setValue(s.candidate_vertical != 0);
}

BopomolaQuickSettings quickFromConfig(const fcitx::BopomolaConfig &cfg) {
    BopomolaQuickSettings out{};
    out.key_scheme = keySchemeToU32(*cfg.keyScheme);
    out.prediction = *cfg.prediction ? 1u : 0u;
    out.rerank = *cfg.rerank ? 1u : 0u;
    out.candidate_vertical = *cfg.candidateVertical ? 1u : 0u;
    return out;
}

// poll.rs TICK_MS (the fallback behind the engine's doorbell, takeBell) and the reap timer of LINUX-C5 §2.2 item 4.
constexpr uint64_t kPollUs = 30 * 1000;
constexpr uint64_t kReapUs = 50 * 1000;
// How late a timer may fire. Not 0: sd-event, fcitx5's event loop, reads that as its default of 250 ms, and the 30 ms poll then came
// 30 to 280 ms after the key.
constexpr uint64_t kTimerAccuracyUs = 1000;

struct OutDeleter {
    void operator()(BopomolaOut *o) const { bopomola_out_free(o); }
};
using OutPtr = std::unique_ptr<BopomolaOut, OutDeleter>;

struct ClientDeleter {
    void operator()(BopomolaClient *c) const { bopomola_client_free(c); }
};

std::string lent(void (*get)(const BopomolaOut *, const uint8_t **, size_t *), const BopomolaOut *o) {
    const uint8_t *p = nullptr;
    size_t n = 0;
    get(o, &p, &n);
    return (p && n) ? std::string(reinterpret_cast<const char *>(p), n) : std::string();
}

const uint8_t *bytes(const std::string &s) { return reinterpret_cast<const uint8_t *>(s.data()); }

uint64_t caps(fcitx::InputContext *ic) {
    // CapabilityFlags is Flags<CapabilityFlag> over uint64_t.
    return static_cast<uint64_t>(ic->capabilityFlags());
}

class BopomolaEngine;

// One input context's handle in the client (its id is the client's own counter, never this pointer) and its poll timer.
class BopomolaState final : public fcitx::InputContextProperty {
public:
    explicit BopomolaState(BopomolaClient *client) : ctx(bopomola_ctx_new(client)) {}
    ~BopomolaState() override {
        timer.reset();
        bopomola_ctx_free(ctx);
    }
    BopomolaState(const BopomolaState &) = delete;
    BopomolaState &operator=(const BopomolaState &) = delete;

    BopomolaCtx *ctx;
    std::unique_ptr<fcitx::EventSourceTime> timer;
    // The auxiliary line of the panel has a hint of ours. Otherwise it is left as it is: other addons write there too.
    bool hinted = false;
};

class BopomolaEngine final : public fcitx::InputMethodEngineV2 {
public:
    explicit BopomolaEngine(fcitx::Instance *instance)
        : instance_(instance), client_(bopomola_client_new()),
          factory_([this](fcitx::InputContext &) { return new BopomolaState(client_.get()); }) {
        instance_->inputContextManager().registerProperty("bopomolaState", &factory_);
        fullWidthAction_ = std::make_unique<FullWidthAction>(this);
        fullWidthRegistered_ =
            instance_->userInterfaceManager().registerAction("bopomola-fullwidth", fullWidthAction_.get());
        simplifiedAction_ = std::make_unique<SimplifiedAction>(this);
        simplifiedRegistered_ =
            instance_->userInterfaceManager().registerAction("bopomola-simplified", simplifiedAction_.get());
        watch(fcitx::EventType::InputContextFocusIn, [this](fcitx::InputContext *ic, BopomolaState *st) {
            const std::string &prog = ic->program();
            bopomola_focus_in(client_.get(), st->ctx, bytes(prog), prog.size());
            syncFullWidthAction(ic);
            syncSimplifiedAction(ic);
        });
        watch(fcitx::EventType::InputContextFocusOut, [this](fcitx::InputContext *ic, BopomolaState *st) { drop(ic, st); });
        // Into a password field mid-composition: dropped at once, nothing committed (§2.2 item 5).
        watch(fcitx::EventType::InputContextCapabilityChanged, [this](fcitx::InputContext *ic, BopomolaState *st) {
            const std::string &prog = ic->program();
            apply(ic, st, bopomola_update(client_.get(), st->ctx, caps(ic), bytes(prog), prog.size()), nullptr);
        });
    }

    ~BopomolaEngine() override {
        if (simplifiedRegistered_ && simplifiedAction_) {
            instance_->userInterfaceManager().unregisterAction(simplifiedAction_.get());
            simplifiedRegistered_ = false;
        }
        simplifiedAction_.reset();
        if (fullWidthRegistered_ && fullWidthAction_) {
            instance_->userInterfaceManager().unregisterAction(fullWidthAction_.get());
            fullWidthRegistered_ = false;
        }
        fullWidthAction_.reset();
    }

    void keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &event) override {
        auto *ic = event.inputContext();
        auto *st = ic->propertyFor(&factory_);
        const auto &key = event.rawKey();
        const std::string &prog = ic->program();
        BopomolaOut *raw = nullptr;
        uint32_t flags = bopomola_key(client_.get(), st->ctx, static_cast<uint32_t>(key.sym()), static_cast<uint32_t>(key.code()),
                                      static_cast<uint32_t>(key.states()), event.isRelease(), static_cast<uint32_t>(event.time()), caps(ic), bytes(prog),
                                      prog.size(), &raw);
        OutPtr out(raw);
        apply(ic, st, flags, out.get());
        if (flags & BOPOMOLA_EAT) {
            event.filterAndAccept();
        }
    }

    void activate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        auto *st = ic ? ic->propertyFor(&factory_) : nullptr;
        if (!st) {
            return;
        }
        const std::string &prog = ic->program();
        bopomola_focus_in(client_.get(), st->ctx, bytes(prog), prog.size());
        syncFullWidthAction(ic);
        syncSimplifiedAction(ic);
    }

    void deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        if (!ic) {
            return;
        }
        if (auto *st = ic->propertyFor(&factory_)) {
            if (keepsText(event, ic)) {
                commitShownAndClear(ic);
            }
            drop(ic, st);
        }
        if (fullWidthAction_) {
            ic->statusArea().removeAction(fullWidthAction_.get());
        }
        if (simplifiedAction_) {
            ic->statusArea().removeAction(simplifiedAction_.get());
        }
    }

    void reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        if (!ic) {
            return;
        }
        if (auto *st = ic->propertyFor(&factory_)) {
            drop(ic, st);
        }
        syncFullWidthAction(ic);
        syncSimplifiedAction(ic);
    }

    std::string subMode(const fcitx::InputMethodEntry &, fcitx::InputContext &ic) override { return mode(ic); }

    const fcitx::Configuration *getConfig() const override { return readConfig(); }

    void setConfig(const fcitx::RawConfig &raw) override { applyConfig(raw); }

    const fcitx::Configuration *getConfigForInputMethod(const fcitx::InputMethodEntry &) const override {
        return readConfig();
    }

    void setConfigForInputMethod(const fcitx::InputMethodEntry &, const fcitx::RawConfig &raw) override {
        applyConfig(raw);
    }

    // A mouse click on candidate `index` (CandidateWord::select).
    void pick(fcitx::InputContext *ic, uint32_t index) {
        auto *st = ic->propertyFor(&factory_);
        const std::string &prog = ic->program();
        BopomolaOut *raw = nullptr;
        uint32_t flags = bopomola_pick(client_.get(), st->ctx, index, caps(ic), bytes(prog), prog.size(), &raw);
        OutPtr out(raw);
        apply(ic, st, flags, out.get());
    }

protected:
    std::string subModeLabelImpl(const fcitx::InputMethodEntry &, fcitx::InputContext &ic) override { return mode(ic); }

private:
    class FullWidthAction final : public fcitx::Action {
    public:
        explicit FullWidthAction(BopomolaEngine *engine) : engine_(engine) { setCheckable(true); }

        std::string shortText(fcitx::InputContext *ic) const override {
            if (!ic || !engine_ || !engine_->owns(ic)) {
                return "半";
            }
            return engine_->isFullWidth(ic) ? "全" : "半";
        }

        std::string longText(fcitx::InputContext *) const override { return "切換全形與半形（Shift+空白）"; }

        std::string icon(fcitx::InputContext *) const override { return ""; }

        bool isChecked(fcitx::InputContext *ic) const override {
            if (!ic || !engine_ || !engine_->owns(ic)) {
                return false;
            }
            return engine_->isFullWidth(ic);
        }

        void activate(fcitx::InputContext *ic) override {
            if (!ic || !engine_ || !engine_->owns(ic)) {
                return;
            }
            engine_->toggleFullWidth(ic);
        }

    private:
        BopomolaEngine *engine_;
    };

    class SimplifiedAction final : public fcitx::Action {
    public:
        explicit SimplifiedAction(BopomolaEngine *engine) : engine_(engine) { setCheckable(true); }

        std::string shortText(fcitx::InputContext *ic) const override {
            if (!ic || !engine_ || !engine_->owns(ic)) {
                return "繁";
            }
            return engine_->isSimplified() ? "簡" : "繁";
        }

        std::string longText(fcitx::InputContext *) const override { return "簡體中文輸出"; }

        std::string icon(fcitx::InputContext *) const override { return ""; }

        bool isChecked(fcitx::InputContext *ic) const override {
            if (!ic || !engine_ || !engine_->owns(ic)) {
                return false;
            }
            return engine_->isSimplified();
        }

        void activate(fcitx::InputContext *ic) override {
            if (!ic || !engine_ || !engine_->owns(ic)) {
                return;
            }
            engine_->toggleSimplified(ic);
        }

    private:
        BopomolaEngine *engine_;
    };

    class Candidate final : public fcitx::CandidateWord {
    public:
        Candidate(BopomolaEngine *engine, uint32_t index, std::string text)
            : fcitx::CandidateWord(fcitx::Text(std::move(text))), engine_(engine), index_(index) {}
        void select(fcitx::InputContext *ic) const override { engine_->pick(ic, index_); }

    private:
        BopomolaEngine *engine_;
        uint32_t index_;
    };

    template <typename F>
    void watch(fcitx::EventType type, F f) {
        watchers_.emplace_back(instance_->watchEvent(type, fcitx::EventWatcherPhase::Default, [this, f](fcitx::Event &e) {
            auto *ic = static_cast<fcitx::InputContextEvent &>(e).inputContext();
            if (owns(ic)) {
                if (auto *st = ic->propertyFor(&factory_)) {
                    f(ic, st);
                }
            }
        }));
    }

    bool owns(fcitx::InputContext *ic) { return ic && instance_->inputMethodEngine(ic) == this; }

    bool isFullWidth(fcitx::InputContext *ic) {
        if (!owns(ic)) {
            return false;
        }
        auto *st = ic->propertyFor(&factory_);
        if (!st) {
            return false;
        }
        return bopomola_full_width(client_.get(), st->ctx);
    }

    void toggleFullWidth(fcitx::InputContext *ic) {
        if (!owns(ic)) {
            return;
        }
        auto *st = ic->propertyFor(&factory_);
        if (!st) {
            return;
        }
        const std::string &prog = ic->program();
        uint32_t flags =
            bopomola_toggle_full_width(client_.get(), st->ctx, caps(ic), bytes(prog), prog.size());
        apply(ic, st, flags, nullptr);
    }

    void syncFullWidthAction(fcitx::InputContext *ic) {
        if (!ic || !fullWidthRegistered_ || !fullWidthAction_) {
            return;
        }
        if (!owns(ic) || !ic->propertyFor(&factory_)) {
            ic->statusArea().removeAction(fullWidthAction_.get());
            return;
        }
        if (bopomola_full_width_enabled(client_.get())) {
            const auto &actions = ic->statusArea().actions(fcitx::StatusGroup::InputMethod);
            if (std::find(actions.begin(), actions.end(), fullWidthAction_.get()) == actions.end()) {
                ic->statusArea().addAction(fcitx::StatusGroup::InputMethod, fullWidthAction_.get());
            }
            fullWidthAction_->update(ic);
        } else {
            ic->statusArea().removeAction(fullWidthAction_.get());
        }
    }

    bool isSimplified() const { return bopomola_simplified_output(client_.get()); }

    void toggleSimplified(fcitx::InputContext *ic) {
        if (!owns(ic)) {
            return;
        }
        auto *st = ic->propertyFor(&factory_);
        if (!st) {
            return;
        }
        const std::string &prog = ic->program();
        uint32_t flags =
            bopomola_toggle_simplified_output(client_.get(), st->ctx, caps(ic), bytes(prog), prog.size());
        apply(ic, st, flags, nullptr);
    }

    void syncSimplifiedAction(fcitx::InputContext *ic) {
        if (!ic || !simplifiedRegistered_ || !simplifiedAction_) {
            return;
        }
        if (!owns(ic) || !ic->propertyFor(&factory_)) {
            ic->statusArea().removeAction(simplifiedAction_.get());
            return;
        }
        const auto &actions = ic->statusArea().actions(fcitx::StatusGroup::InputMethod);
        if (std::find(actions.begin(), actions.end(), simplifiedAction_.get()) == actions.end()) {
            ic->statusArea().addAction(fcitx::StatusGroup::InputMethod, simplifiedAction_.get());
        }
        simplifiedAction_->update(ic);
    }

    std::string mode(fcitx::InputContext &ic) {
        return bopomola_ascii(ic.propertyFor(&factory_)->ctx) ? "英" : "中";
    }

    // Whether the text on screen stays when this input method is deactivated: the user switched to another one. Not on focus out: fcitx5
    // (or the app, with ClientUnfocusCommit) has already committed it. Not when the field turns into a password field: that arrives as a
    // switch as well, before the new flags are set, so capabilityFlags() still has the old ones and only the reason tells.
    static bool keepsText(const fcitx::InputContextEvent &event, const fcitx::InputContext *ic) {
        if (event.type() != fcitx::EventType::InputContextSwitchInputMethod) {
            return false;
        }
        const auto &switched = static_cast<const fcitx::InputContextSwitchInputMethodEvent &>(event);
        return switched.reason() != fcitx::InputMethodSwitchedReason::CapabilityChanged &&
               !ic->capabilityFlags().test(fcitx::CapabilityFlag::Password);
    }

    // deactivate, reset, focus out: the engine drops the composition (Release, 40 ms) and the panel is cleared.
    void drop(fcitx::InputContext *ic, BopomolaState *st) {
        uint32_t flags = bopomola_release(client_.get(), st->ctx);
        clearPanel(ic);
        st->hinted = false;
        if (flags & BOPOMOLA_FULL_WIDTH) {
            syncFullWidthAction(ic);
        }
        if (flags & BOPOMOLA_SIMPLIFIED) {
            syncSimplifiedAction(ic);
        }
    }

    // Takes the composition on screen out of the panel. The caller commits it and updates the screen.
    std::string takeShown(fcitx::InputContext *ic) {
        auto &panel = ic->inputPanel();
        std::string shown =
            (ic->capabilityFlags().test(fcitx::CapabilityFlag::Preedit) ? panel.clientPreedit() : panel.preedit()).toString();
        panel.reset();
        return shown;
    }

    // The engine's state for this composition is gone, or about to be: the text it showed stays, as on Windows.
    void commitShownAndClear(fcitx::InputContext *ic) {
        std::string shown = takeShown(ic);
        clearPanel(ic);
        if (!shown.empty()) {
            ic->commitString(shown);
        }
    }

    void clearPanel(fcitx::InputContext *ic) {
        ic->inputPanel().reset();
        ic->updatePreedit();
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }

    void apply(fcitx::InputContext *ic, BopomolaState *st, uint32_t flags, const BopomolaOut *out) {
        std::string ended;
        if (flags & BOPOMOLA_END) {
            if (out) {
                // One commit with what `out` brings: an app may keep only the last of two in one round.
                ended = takeShown(ic);
            } else {
                commitShownAndClear(ic);
            }
        } else if (flags & BOPOMOLA_CLEAR) {
            clearPanel(ic);
        }
        if (out) {
            show(ic, out, std::move(ended));
        }
        syncHint(ic, st);
        if (flags & BOPOMOLA_POLL) {
            armPoll(ic, st);
        }
        if (flags & BOPOMOLA_MODE) {
            ic->updateUserInterface(fcitx::UserInterfaceComponent::StatusArea);
            instance_->showInputMethodInformation(ic);
        }
        if (flags & BOPOMOLA_FULL_WIDTH) {
            syncFullWidthAction(ic);
        }
        if (flags & BOPOMOLA_SIMPLIFIED) {
            syncSimplifiedAction(ic);
        }
        if (flags & BOPOMOLA_REAP) {
            armReap();
        }
        takeBell();
    }

    // What Enter does while something is marked, and what came of it. In a line of its own: the preedit may be in the panel as well.
    void syncHint(fcitx::InputContext *ic, BopomolaState *st) {
        const uint8_t *p = nullptr;
        size_t n = 0;
        bopomola_hint(st->ctx, &p, &n);
        std::string hint(reinterpret_cast<const char *>(p), n);
        if (hint.empty() && !st->hinted) {
            return;
        }
        st->hinted = !hint.empty();
        auto &panel = ic->inputPanel();
        if (panel.auxDown().toString() != hint) {
            panel.setAuxDown(fcitx::Text(hint));
            ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
        }
    }

    // `ended`: the text of a composition that ended just before `out`, committed in front of what `out` commits.
    void show(fcitx::InputContext *ic, const BopomolaOut *out, std::string ended) {
        std::string commit = std::move(ended) + lent(bopomola_out_commit, out);
        if (!commit.empty()) {
            ic->commitString(commit);
        }
        auto &panel = ic->inputPanel();
        fcitx::Text preedit;
        std::string text = lent(bopomola_out_preedit, out);
        if (!text.empty()) {
            // What is marked stands out. With nothing marked `from` and `to` stay 0, and it is all one piece.
            size_t from = 0, to = 0;
            bopomola_out_mark(out, &from, &to);
            const auto piece = [&](size_t start, size_t end, fcitx::TextFormatFlags format) {
                if (start < end) {
                    preedit.append(text.substr(start, end - start), format);
                }
            };
            piece(0, from, fcitx::TextFormatFlag::Underline);
            piece(from, to, {fcitx::TextFormatFlag::Underline, fcitx::TextFormatFlag::HighLight});
            piece(to, text.size(), fcitx::TextFormatFlag::Underline);
            preedit.setCursor(static_cast<int>(bopomola_out_cursor(out)));
        }
        if (ic->capabilityFlags().test(fcitx::CapabilityFlag::Preedit)) {
            panel.setClientPreedit(preedit);
            panel.setPreedit(fcitx::Text());
        } else {
            panel.setPreedit(preedit);
            panel.setClientPreedit(fcitx::Text());
        }
        size_t n = bopomola_out_candidate_count(out);
        if (n == 0) {
            panel.setCandidateList(nullptr);
        } else {
            int selected = bopomola_out_selected(out);
            auto list = std::make_unique<fcitx::CommonCandidateList>();
            list->setPageSize(static_cast<int>(n));
            list->setLayoutHint(bopomola_out_vertical(out) ? fcitx::CandidateLayoutHint::Vertical : fcitx::CandidateLayoutHint::Horizontal);
            std::vector<std::string> labels(n);
            for (size_t i = 0; i < n; ++i) {
                const uint8_t *p = nullptr;
                size_t len = 0;
                bopomola_out_candidate_label(out, i, &p, &len);
                labels[i] = std::string(reinterpret_cast<const char *>(p), len);
            }
            list->setLabels(labels);
            for (size_t i = 0; i < n; ++i) {
                const uint8_t *p = nullptr;
                size_t len = 0;
                bopomola_out_candidate(out, i, &p, &len);
                list->append(std::make_unique<Candidate>(this, static_cast<uint32_t>(i), std::string(reinterpret_cast<const char *>(p), len)));
            }
            // -1: no highlight (the passive row). setGlobalCursorIndex, not setCursorIndex: it exists since fcitx5 5.0 (Ubuntu 22.04 ships
            // 5.0.14, Debian 12 5.0.21, neither has setCursorIndex), and it takes a negative index as "no cursor", while setCursorIndex
            // throws std::invalid_argument on -1. The list is one page (page size n), so the global index is the index on the page.
            list->setGlobalCursorIndex(selected);
            panel.setCandidateList(std::move(list));
        }
        ic->updatePreedit();
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }

    // What the poll timer and the doorbell do: ask for a finished rerank or prediction and show it.
    void tick(fcitx::InputContext *ic) {
        auto *st = ic->propertyFor(&factory_);
        BopomolaOut *raw = nullptr;
        uint32_t flags = bopomola_tick(client_.get(), st->ctx, &raw);
        OutPtr out(raw);
        apply(ic, st, flags, out.get());
    }

    // The engine's doorbell (LINUX-WAKE-1), one per connection: watched from here on. Without one, or when it cannot be watched, the
    // poll timer alone does the work. Not from the doorbell's own callback, which must not destroy its own source.
    void takeBell() {
        if (ringing_) {
            return;
        }
        int fd = bopomola_take_bell(client_.get());
        if (fd < 0) {
            return;
        }
        // The old source goes before the descriptor it watches.
        bellSource_.reset();
        bellFd_.reset();
        bellFd_ = fcitx::UnixFD::own(fd);
        try {
            bellSource_ = instance_->eventLoop().addIOEvent(
                bellFd_.fd(), fcitx::IOEventFlag::In,
                [this](fcitx::EventSourceIO *source, int bell, fcitx::IOEventFlags flags) { return onBell(source, bell, flags); });
        } catch (...) {
            // addIOEvent throws when the loop does not take the descriptor; typing must not depend on it.
            bellSource_.reset();
            bellFd_.reset();
        }
    }

    bool onBell(fcitx::EventSourceIO *source, int bell, fcitx::IOEventFlags flags) {
        char rings[64];
        ssize_t n = recv(bell, rings, sizeof(rings), MSG_DONTWAIT);
        if (n > 0) {
            // The context whose poll timer was armed last, if it still waits: the engine composes for one context at a time.
            auto *ic = polling_.get();
            auto *st = ic ? ic->propertyFor(&factory_) : nullptr;
            if (st && st->timer && st->timer->isEnabled()) {
                struct Scope {
                    bool &on;
                    explicit Scope(bool &b) : on(b) { on = true; }
                    ~Scope() { on = false; }
                } scope(ringing_);
                tick(ic);
            }
            return true;
        }
        bool again = n < 0 && (errno == EINTR || errno == EAGAIN);
        if (!again || flags.test(fcitx::IOEventFlag::Err) || flags.test(fcitx::IOEventFlag::Hup)) {
            // The connection is gone (or the descriptor is broken): the event is level-triggered and would fire forever.
            source->setEnabled(false);
        }
        return true;
    }

    // The poll timer is made once per context and re-armed from its own callback; it is never destroyed inside it.
    void armPoll(fcitx::InputContext *ic, BopomolaState *st) {
        polling_ = ic->watch();
        if (!st->timer) {
            // The timer lives in the context's property, so it never outlives `ic`.
            st->timer = instance_->eventLoop().addTimeEvent(CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + kPollUs, kTimerAccuracyUs,
                                                            [this, ic](fcitx::EventSourceTime *, uint64_t) {
                                                                tick(ic);
                                                                return true;
                                                            });
        } else {
            st->timer->setNextInterval(kPollUs);
            st->timer->setOneShot();
        }
    }

    void armReap() {
        if (!reapTimer_) {
            reapTimer_ = instance_->eventLoop().addTimeEvent(CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + kReapUs, kTimerAccuracyUs,
                                                             [this](fcitx::EventSourceTime *source, uint64_t) {
                                                                 if (bopomola_reap(client_.get())) {
                                                                     source->setNextInterval(kReapUs);
                                                                     source->setOneShot();
                                                                 }
                                                                 return true;
                                                             });
        } else {
            reapTimer_->setNextInterval(kReapUs);
            reapTimer_->setOneShot();
        }
    }

    const fcitx::Configuration *readConfig() const {
        if (bopomola_settings_read(client_.get(), &last_sent_)) {
            has_last_sent_ = true;
            syncConfigFromQuick(config_, last_sent_);
        }
        return &config_;
    }

    void applyConfig(const fcitx::RawConfig &raw) {
        // Count how many of the 4 quick-settings keys are explicitly present in `raw`.
        // Full form submissions from fcitx5-configtool send all 4 keys, so we diff against the
        // cached `last_sent_` from `getConfig()` to avoid clobbering concurrent external edits.
        // Partial direct D-Bus `SetConfig` calls omit untouched keys (< 4 present), so refresh
        // `last_sent_` from the current effective value so explicitly supplied keys always take effect.
        int present = (raw.get("KeyScheme") != nullptr) + (raw.get("Prediction") != nullptr) +
                      (raw.get("Rerank") != nullptr) + (raw.get("CandidateVertical") != nullptr);
        if (!has_last_sent_ || present < 4) {
            if (!bopomola_settings_read(client_.get(), &last_sent_)) {
                return;
            }
            has_last_sent_ = true;
        }
        syncConfigFromQuick(config_, last_sent_);
        config_.load(raw, true);
        BopomolaQuickSettings next = quickFromConfig(config_);
        bool key_scheme_changed = last_sent_.key_scheme != next.key_scheme;
        if (bopomola_settings_apply_async(client_.get(), &last_sent_, &next)) {
            last_sent_ = next;
            instance_->inputContextManager().foreach([this, key_scheme_changed](fcitx::InputContext *ic) {
                if (owns(ic)) {
                    uint32_t rflags = 0;
                    if (key_scheme_changed) {
                        if (auto *st = ic->propertyFor(&factory_)) {
                            commitShownAndClear(ic);
                            rflags = bopomola_release(client_.get(), st->ctx);
                        }
                    }
                    syncFullWidthAction(ic);
                    if (rflags & BOPOMOLA_SIMPLIFIED) {
                        syncSimplifiedAction(ic);
                    }
                }
                return true;
            });
        }
    }

    fcitx::Instance *instance_;
    std::unique_ptr<BopomolaClient, ClientDeleter> client_;
    mutable fcitx::BopomolaConfig config_;
    mutable BopomolaQuickSettings last_sent_{2, 1, 1, 1};
    mutable bool has_last_sent_ = false;
    std::unique_ptr<fcitx::EventSourceTime> reapTimer_;
    std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>> watchers_;
    // Destroyed before `client_` so every context's handle is freed while the client is still alive.
    fcitx::FactoryFor<BopomolaState> factory_;
    // The engine's doorbell. The source is declared after its descriptor, so it is destroyed first.
    fcitx::UnixFD bellFd_;
    std::unique_ptr<fcitx::EventSourceIO> bellSource_;
    fcitx::TrackableObjectReference<fcitx::InputContext> polling_;
    bool ringing_ = false;
    bool fullWidthRegistered_ = false;
    bool simplifiedRegistered_ = false;
    // Last: destroyed first (after explicit unregisterAction in ~BopomolaEngine), strictly before `factory_` and `client_`.
    std::unique_ptr<FullWidthAction> fullWidthAction_;
    std::unique_ptr<SimplifiedAction> simplifiedAction_;
};

class BopomolaFactory final : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override { return new BopomolaEngine(manager->instance()); }
};

} // namespace

FCITX_ADDON_FACTORY(BopomolaFactory);
