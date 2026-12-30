//! The server's integration tests in one test binary, so the crates they
//! use are linked once rather than once per file.

mod support;

mod accounts_tcp;
mod anthropic_tcp;
mod chat_tcp;
mod combos_tcp;
mod commands_tcp;
mod compaction_tcp;
mod company_tcp;
mod deepai_flows;
mod github_tcp;
mod gui_thread_tcp;
mod import_command;
mod kb_tcp;
mod live_api;
mod live_company;
mod live_environment;
mod live_goal;
mod live_plugins;
mod live_tool_search;
mod live_tools;
mod measure_server;
mod oauth_flows;
mod pool_tcp;
mod remote_ws;
mod rules_behavior;
mod rules_efficiency;
mod rules_experiment;
mod rules_import;
mod run_command;
mod sandbox_windows;
mod server_start;
mod server_tcp;
mod settings_screen_tcp;
mod settings_tcp;
mod stats_tcp;
mod turn_tcp;
