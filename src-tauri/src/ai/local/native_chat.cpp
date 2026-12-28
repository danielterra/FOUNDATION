#include "chat.h"
#include "log.h"

#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>

namespace {

struct ModelChatProfile {
    common_chat_templates_ptr templates;
};

char * take_json(const common_json & value) {
    const std::string text = value.dump();
    auto * output = static_cast<char *>(std::malloc(text.size() + 1));
    if (output) {
        std::memcpy(output, text.c_str(), text.size() + 1);
    }
    return output;
}

} // namespace

extern "C" void * foundation_chat_profile_create(const char * source, const char * bos,
                                                 const char * eos) noexcept {
    if (!source || !*source || !bos || !eos) return nullptr;
    try {
        // The upstream parser logs raw output on malformed or partial frames.
        // Foundation records only the sanitized error returned through this ABI.
        static std::once_flag log_settings;
        std::call_once(log_settings, [] { common_log_set_verbosity_thold(-1); });
        auto templates = common_chat_templates_init(nullptr, source, bos, eos);
        if (!templates || !common_chat_templates_was_explicit(templates.get())) return nullptr;
        return new ModelChatProfile{std::move(templates)};
    } catch (...) {
        return nullptr;
    }
}

extern "C" void foundation_chat_profile_free(void * profile) noexcept {
    delete static_cast<ModelChatProfile *>(profile);
}

extern "C" void foundation_chat_string_free(char * text) noexcept {
    std::free(text);
}

extern "C" char * foundation_chat_render(void * profile, const char * specification) noexcept {
    if (!profile || !specification) return nullptr;
    try {
        const auto input = common_json::parse(specification);
        common_chat_templates_inputs request;
        request.messages = common_chat_msgs_parse_oaicompat(input.at("messages"));
        request.tools = common_chat_tools_parse_oaicompat(input.at("tools"));
        request.enable_thinking = input.at("thinking").get<bool>();
        request.reasoning_format = COMMON_REASONING_FORMAT_DEEPSEEK;
        if (input.at("reasoning_effort").is_string()) {
            request.chat_template_kwargs["reasoning_effort"] = input.at("reasoning_effort").dump();
            request.chat_template_kwargs["preserve_thinking"] = "false";
        }

        request.parallel_tool_calls = true;
        const auto & effective = static_cast<ModelChatProfile *>(profile)->templates;
        if (request.enable_thinking && !common_chat_templates_support_enable_thinking(effective.get())) {
            return nullptr;
        }
        const auto result = common_chat_templates_apply(effective.get(), request);
        if (result.prompt.empty() || (!request.tools.empty() && result.parser.empty())) return nullptr;
        auto triggers = common_json::array();
        for (const auto & trigger : result.grammar_triggers) {
            switch (trigger.type) {
                case COMMON_GRAMMAR_TRIGGER_TYPE_TOKEN: triggers.push_back(trigger.token); break;
                case COMMON_GRAMMAR_TRIGGER_TYPE_WORD: triggers.push_back(regex_escape(trigger.value)); break;
                case COMMON_GRAMMAR_TRIGGER_TYPE_PATTERN: triggers.push_back(trigger.value); break;
                case COMMON_GRAMMAR_TRIGGER_TYPE_PATTERN_FULL:
                    triggers.push_back(trigger.value.empty() ? "^$"
                        : (trigger.value.front() == '^' ? "" : "^") + trigger.value
                            + (trigger.value.back() == '$' ? "" : "$"));
                    break;
            }
        }
        return take_json(common_json{
            {"prompt", result.prompt}, {"format", static_cast<int>(result.format)},
            {"generation_prompt", result.generation_prompt}, {"parser", result.parser},
            {"grammar", result.grammar}, {"grammar_lazy", result.grammar_lazy},
            {"grammar_triggers", triggers}, {"additional_stops", result.additional_stops},
            {"preserved_tokens", result.preserved_tokens}
        });
    } catch (...) {
        // Do not echo input text or template diagnostics across the application boundary.
        return nullptr;
    }
}

extern "C" char * foundation_chat_parse(const char * frame, const char * output, bool partial) noexcept {
    if (!frame || !output) return nullptr;
    try {
        const auto config = common_json::parse(frame);
        const auto format = config.at("format").get<int>();
        if (format < COMMON_CHAT_FORMAT_CONTENT_ONLY || format >= COMMON_CHAT_FORMAT_COUNT) return nullptr;
        common_chat_parser_params params;
        params.format = static_cast<common_chat_format>(format);
        params.reasoning_format = COMMON_REASONING_FORMAT_DEEPSEEK;
        params.generation_prompt = config.at("generation_prompt").get<std::string>();
        const auto parser = config.at("parser").get<std::string>();
        if (!parser.empty()) params.parser.load(parser);
        const auto result = common_chat_parse(output, partial, params);
        auto tool_calls = common_json::array();
        for (const auto & call : result.tool_calls) {
            tool_calls.push_back(common_json{{"name", call.name}, {"arguments", call.arguments}});
        }
        return take_json(common_json{
            {"content", result.content}, {"reasoning", result.reasoning_content}, {"tool_calls", tool_calls}
        });
    } catch (...) {
        return nullptr;
    }
}
