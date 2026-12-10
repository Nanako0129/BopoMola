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

#include <fcitx-utils/event.h>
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
#include <fcitx/text.h>
#include <fcitx/userinterface.h>

#include <memory>
#include <string>
#include <utility>
#include <vector>

namespace {

// poll.rs TICK_MS and the reap timer of LINUX-C5 §2.2 item 4.
constexpr uint64_t kPollUs = 30 * 1000;
constexpr uint64_t kReapUs = 50 * 1000;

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
};

class BopomolaEngine final : public fcitx::InputMethodEngineV2 {
public:
    explicit BopomolaEngine(fcitx::Instance *instance)
        : instance_(instance), client_(bopomola_client_new()),
          factory_([this](fcitx::InputContext &) { return new BopomolaState(client_.get()); }) {
        instance_->inputContextManager().registerProperty("bopomolaState", &factory_);
        watch(fcitx::EventType::InputContextFocusIn, [this](fcitx::InputContext *ic, BopomolaState *st) {
            const std::string &prog = ic->program();
            bopomola_focus_in(client_.get(), st->ctx, bytes(prog), prog.size());
        });
        watch(fcitx::EventType::InputContextFocusOut, [this](fcitx::InputContext *ic, BopomolaState *st) { drop(ic, st); });
        // Into a password field mid-composition: dropped at once, nothing committed (§2.2 item 5).
        watch(fcitx::EventType::InputContextCapabilityChanged, [this](fcitx::InputContext *ic, BopomolaState *st) {
            const std::string &prog = ic->program();
            apply(ic, st, bopomola_update(client_.get(), st->ctx, caps(ic), bytes(prog), prog.size()), nullptr);
        });
    }

    void keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &event) override {
        auto *ic = event.inputContext();
        auto *st = ic->propertyFor(&factory_);
        const auto &key = event.rawKey();
        const std::string &prog = ic->program();
        BopomolaOut *raw = nullptr;
        uint32_t flags = bopomola_key(client_.get(), st->ctx, static_cast<uint32_t>(key.sym()), static_cast<uint32_t>(key.code()),
                                      static_cast<uint32_t>(key.states()), event.isRelease(), caps(ic), bytes(prog), prog.size(), &raw);
        OutPtr out(raw);
        apply(ic, st, flags, out.get());
        if (flags & BOPOMOLA_EAT) {
            event.filterAndAccept();
        }
    }

    void activate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) override {
        auto *ic = event.inputContext();
        const std::string &prog = ic->program();
        bopomola_focus_in(client_.get(), ic->propertyFor(&factory_)->ctx, bytes(prog), prog.size());
    }

    void deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) override {
        drop(event.inputContext(), event.inputContext()->propertyFor(&factory_));
    }

    void reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) override {
        drop(event.inputContext(), event.inputContext()->propertyFor(&factory_));
    }

    std::string subMode(const fcitx::InputMethodEntry &, fcitx::InputContext &ic) override { return mode(ic); }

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
            if (instance_->inputMethodEngine(ic) == this) {
                f(ic, ic->propertyFor(&factory_));
            }
        }));
    }

    std::string mode(fcitx::InputContext &ic) {
        return bopomola_ascii(ic.propertyFor(&factory_)->ctx) ? "英" : "中";
    }

    // deactivate, reset, focus out: the engine drops the composition (Release, 40 ms) and the panel is cleared.
    void drop(fcitx::InputContext *ic, BopomolaState *st) {
        bopomola_release(client_.get(), st->ctx);
        clearPanel(ic);
    }

    void clearPanel(fcitx::InputContext *ic) {
        ic->inputPanel().reset();
        ic->updatePreedit();
        ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }

    void apply(fcitx::InputContext *ic, BopomolaState *st, uint32_t flags, const BopomolaOut *out) {
        auto &panel = ic->inputPanel();
        if (flags & BOPOMOLA_END) {
            // The engine's state for this composition is gone: the text it showed stays, as on Windows.
            std::string shown = (ic->capabilityFlags().test(fcitx::CapabilityFlag::Preedit) ? panel.clientPreedit() : panel.preedit()).toString();
            clearPanel(ic);
            if (!shown.empty()) {
                ic->commitString(shown);
            }
        } else if (flags & BOPOMOLA_CLEAR) {
            clearPanel(ic);
        }
        if (out) {
            show(ic, out);
        }
        if (flags & BOPOMOLA_POLL) {
            armPoll(ic, st);
        }
        if (flags & BOPOMOLA_MODE) {
            ic->updateUserInterface(fcitx::UserInterfaceComponent::StatusArea);
            instance_->showInputMethodInformation(ic);
        }
        if (flags & BOPOMOLA_REAP) {
            armReap();
        }
    }

    void show(fcitx::InputContext *ic, const BopomolaOut *out) {
        std::string commit = lent(bopomola_out_commit, out);
        if (!commit.empty()) {
            ic->commitString(commit);
        }
        auto &panel = ic->inputPanel();
        fcitx::Text preedit;
        std::string text = lent(bopomola_out_preedit, out);
        if (!text.empty()) {
            preedit.append(text, fcitx::TextFormatFlag::Underline);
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
            // An open window: 1-9; the passive prediction row: ⇥ on its first item (Tab enters it), nothing on the rest.
            std::vector<std::string> labels(n);
            for (size_t i = 0; i < n; ++i) {
                labels[i] = selected >= 0 ? (i < 9 ? std::to_string(i + 1) : std::string()) : (i == 0 ? std::string("⇥") : std::string());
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

    // The poll timer is made once per context and re-armed from its own callback; it is never destroyed inside it.
    void armPoll(fcitx::InputContext *ic, BopomolaState *st) {
        if (!st->timer) {
            // The timer lives in the context's property, so it never outlives `ic`.
            st->timer = instance_->eventLoop().addTimeEvent(CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + kPollUs, 0,
                                                            [this, ic](fcitx::EventSourceTime *, uint64_t) {
                                                                auto *s = ic->propertyFor(&factory_);
                                                                BopomolaOut *raw = nullptr;
                                                                uint32_t flags = bopomola_tick(client_.get(), s->ctx, &raw);
                                                                OutPtr out(raw);
                                                                apply(ic, s, flags, out.get());
                                                                return true;
                                                            });
        } else {
            st->timer->setNextInterval(kPollUs);
            st->timer->setOneShot();
        }
    }

    void armReap() {
        if (!reapTimer_) {
            reapTimer_ = instance_->eventLoop().addTimeEvent(CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + kReapUs, 0,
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

    fcitx::Instance *instance_;
    std::unique_ptr<BopomolaClient, ClientDeleter> client_;
    std::unique_ptr<fcitx::EventSourceTime> reapTimer_;
    std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>> watchers_;
    // Last: destroyed first, so every context's handle is freed while the client is still alive.
    fcitx::FactoryFor<BopomolaState> factory_;
};

class BopomolaFactory final : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override { return new BopomolaEngine(manager->instance()); }
};

} // namespace

FCITX_ADDON_FACTORY(BopomolaFactory);
