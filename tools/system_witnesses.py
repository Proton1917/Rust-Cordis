import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

from project_proof_scope import clean_revision
from verify_semantics import write_evidence


ROOT = Path(__file__).resolve().parents[1]
SCHEMA = "cordis-system-witnesses/v1"
WITNESS_PREFIX = "CORDIS_WITNESS\t"


class WitnessError(RuntimeError):
    pass


def _digest_files(paths):
    digests = {}
    for rel in sorted(set(paths)):
        path = ROOT / rel
        if path.is_file():
            digests[rel] = hashlib.sha256(path.read_bytes()).hexdigest()
        elif path.is_dir():
            for child in sorted(path.rglob("*")):
                if any(part in {"node_modules", "dist", "__pycache__", "target", ".lake"} for part in child.parts):
                    continue
                if child.is_file() and child.suffix in {".rs", ".py", ".ts", ".mjs", ".wit", ".toml"}:
                    digests[str(child.relative_to(ROOT))] = hashlib.sha256(child.read_bytes()).hexdigest()
    return digests


def extract_observations(stdout):
    observations = []
    for line in stdout.splitlines():
        if line.startswith(WITNESS_PREFIX):
            raw = line[len(WITNESS_PREFIX):]
            try:
                observations.append(json.loads(raw))
            except json.JSONDecodeError as err:
                raise WitnessError(f"invalid CORDIS_WITNESS JSON: {raw}") from err
    return observations


def parse_listed_tests(stdout):
    listed = set()
    for line in stdout.splitlines():
        if line.endswith(": test"):
            listed.add(line[:-len(": test")])
    return listed


def parse_rust_test_results(stdout):
    results = {}
    for line in stdout.splitlines():
        match = re.match(r"^test (.+?) \.\.\. (ok|FAILED|ignored)\b", line)
        if not match:
            continue
        name, outcome = match[1], match[2]
        if name in results:
            raise WitnessError(f"duplicate test result: {name}")
        results[name] = outcome
    return results


def _locate_rust_binary(package, target_kind, target_name):
    cmd = ["cargo", "test", "--locked", "-p", package, "--no-run", "--message-format=json"]
    cmd.append("--lib" if target_kind == "lib" else "--test")
    if target_kind != "lib":
        cmd.append(target_name)
    proc = subprocess.run(cmd, cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if proc.returncode != 0:
        raise WitnessError(f"cargo build failed for {package}/{target_name}:\n{proc.stderr}")
    for line in proc.stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact" or not msg.get("executable"):
            continue
        target = msg.get("target", {})
        kinds = set(target.get("kind", []))
        if target_kind == "lib" and "lib" in kinds and msg.get("profile", {}).get("test"):
            return Path(msg["executable"]), target.get("src_path", "")
        if target_kind == "test" and target.get("name") == target_name and "test" in kinds:
            return Path(msg["executable"]), target.get("src_path", "")
    raise WitnessError(f"compiled test binary not found: {package}/{target_kind}:{target_name}")


def run_rust_tests(package, target_kind, target_name, expected_tests):
    binary, src_path = _locate_rust_binary(package, target_kind, target_name)
    if not src_path or not Path(src_path).is_file():
        raise WitnessError(f"missing source path for {package}/{target_name}: {src_path}")
    listed = parse_listed_tests(subprocess.check_output([str(binary), "--list", "--format", "terse"], cwd=ROOT, text=True))
    missing = sorted(set(expected_tests) - listed)
    if missing:
        raise WitnessError(f"{package}/{target_name}: missing compiled tests {missing}")

    executed = {}
    observations = []
    for name in expected_tests:
        proc = subprocess.run(
            [str(binary), "--exact", name, "--nocapture", "--color", "never"],
            cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        outcomes = parse_rust_test_results(proc.stdout)
        if outcomes.get(name) != "ok" or len(outcomes) != 1 or proc.returncode != 0:
            raise WitnessError(f"{package}/{target_name}::{name} failed (outcomes={outcomes}):\n{proc.stdout[-2000:]}")
        key = f"{package}/{target_name}::{name}"
        executed[key] = {"status": "ok", "src_path": str(Path(src_path).resolve().relative_to(ROOT.resolve()))}
        observations.extend(extract_observations(proc.stdout))
    return executed, observations


def run_cargo_example(package, example):
    proc = subprocess.run(
        ["cargo", "run", "--locked", "-p", package, "--example", example],
        cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    if proc.returncode != 0:
        raise WitnessError(f"example {package}/{example} failed:\n{proc.stdout[-2000:]}")
    return {f"{package}/example:{example}": {"status": "ok"}}, extract_observations(proc.stdout)


def run_python_unittest(pattern):
    proc = subprocess.run(
        [sys.executable, "-m", "unittest", "discover", "-s", "tools/tests", "-p", pattern, "-v"],
        cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    if proc.returncode != 0 or "Ran 0 tests" in proc.stdout or "skipped=" in proc.stdout:
        raise WitnessError(f"python unittest {pattern} failed:\n{proc.stdout[-2000:]}")
    return {f"python-unittest:{pattern}": {"status": "ok"}}, extract_observations(proc.stdout)


GROUPS = {
    "core_context": {
        "sources": ["crates/cordis/src", "crates/cordis/tests/epoch_context.rs", "crates/cordis/tests/concurrency.rs", "crates/cordis/tests/plugin_principle.rs"],
        "steps": [
            ("rust", "cordis", "test", "epoch_context", [
                "epoch_guards_follow_derived_views_and_cannot_be_rebound",
                "child_scope_owns_its_effects_under_its_own_epoch",
                "retired_view_reads_its_committed_service_during_cleanup",
                "admitted_effect_finishes_its_cleanup_handoff_before_retirement",
            ]),
            ("rust", "cordis", "test", "concurrency", [
                "rejected_spawn_records_failure_and_preserves_reconciliation",
                "rejected_effect_cleanup_resumes_original_future_on_dispose",
                "rejected_fiber_cleanup_resumes_original_transition_on_dispose",
                "restart_queued_behind_another_thread_must_not_settle_early",
            ]),
            ("rust", "cordis", "test", "plugin_principle", [
                "extensions_replace_through_declared_dependencies_and_owned_effects",
                "composed_extensions_keep_instance_identity_and_parent_ownership",
                "registered_inverses_restore_context_state",
                "coeffect_views_preserve_parent_metadata_and_registration_realm",
            ]),
        ],
    },
    "transport_and_channels": {
        "sources": ["crates/cordis-up/src", "crates/cordis-routing/src", "crates/cordis-channels/src/lib.rs"],
        "steps": [
            ("rust", "cordis-up", "test", "byte_admission", [
                "full_notification_queue_retires_without_waiting_for_a_reverse_reply",
                "data_byte_limit_preserves_reserved_controls_and_fifo",
            ]),
            ("rust", "cordis-up", "test", "queued_deadlines", [
                "cancellation_retracts_a_writer_owned_frame_before_its_first_byte",
                "a_partly_written_request_keeps_its_frame_and_then_sends_cancel",
                "expired_queued_request_is_retracted_and_releases_its_exports",
                "queued_invoke_budget_is_updated_at_the_first_write",
            ]),
            ("rust", "cordis-up", "test", "rpc_ownership", [
                "taking_received_value_preserves_imported_resource_lifetime",
                "queued_notification_releases_value_before_waiting_and_cancels_its_commit",
            ]),
            ("rust", "cordis-routing", "lib", "cordis-routing", [
                "directory::tests::outgoing_batch_cancellation_observes_first_positive_write",
                "directory::tests::release_retire_rollback_and_both_connection_ends_unlink_every_index",
                "directory::tests::source_reclaim_preserves_unrelated_routes_and_numbering",
            ]),
            ("rust", "cordis-channels", "lib", "cordis-channels", [
                "tests::unauthorized_connection_is_rejected_with_code_9",
                "tests::non_monotonic_channel_id_is_rejected_with_code_2",
                "tests::exceeding_channel_budget_is_rejected_with_code_8",
                "tests::unknown_channel_frame_and_close_are_rejected",
                "tests::open_frame_close_and_revoke_close_owned_channels",
            ]),
        ],
    },
    "native_retirement": {
        "sources": ["crates/cordis-abi/src", "crates/cordis-host/src", "crates/cordis-process/src"],
        "steps": [
            ("rust", "cordis-abi", "test", "layout", [
                "abi_v1_matches_layout_record",
                "abi_v1_1_extension_matches_layout_record",
            ]),
            ("rust", "cordis-abi", "test", "boundary", [
                "objects_transfer_values_in_both_directions_and_keep_code_leased_during_drop",
                "cancellation_releases_the_future_and_its_saved_waker",
                "explicit_drop_reports_failure_and_raii_drop_logs_it_after_releasing_the_lease",
            ]),
            ("rust", "cordis-host", "test", "native", [
                "native_library_swap_and_rollback",
                "native_retirement_metrics_and_open_handle_policy",
                "native_cache_scan_preserves_restart_and_replacement",
                "abort_isolates_group",
            ]),
        ],
    },
    "deployment_and_storage": {
        "sources": ["crates/cordis-runtime/src", "crates/cordis-supervisor/src", "crates/cordis-runtime/tests/runtime.rs"],
        "steps": [
            ("rust", "cordis-runtime", "lib", "cordis-runtime", [
                "storage::tests::interrupted_deployment_restores_code_and_consumed_state_together",
                "storage::tests::cleanup_error_preserves_the_committed_source_and_base",
                "storage::tests::write_and_marker_faults_preserve_the_previously_committed_deployment",
                "storage::tests::checkpoint_roundtrip_validation_and_directory_sync",
            ]),
            ("rust", "cordis-runtime", "test", "runtime", [
                "management_and_checkpoints_survive_core_restart",
                "rollback_returns_to_previous_version_across_restart",
                "batch_restores_configuration_and_accepts_joint_interface_change",
                "batch_tickets_report_results_and_resubmit_after_core_restart",
                "shutdown_ticket_is_accepted_while_state_export_is_waiting",
                "reload_rediscovers_moved_source_and_keeps_the_running_copy",
                "offline::offline_queries_observe_atomic_commits_and_empty_deployments",
                "confirmation::batch_confirmation_discard_is_persisted_and_published",
            ]),
            ("rust", "cordis-supervisor", "test", "manager", [
                "state_transitions::batch_replacement_preserves_implicit_downstream_state",
                "state_transitions::confirmation_rollback_reports_discarded_dependent_state",
            ]),
        ],
    },
    "llm_streaming": {
        "sources": ["plugins/llm-mock/src", "plugins/llm-api/src", "plugins/stream-api/src", "crates/cordis-runtime/tests/llm_streaming_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "llm_streaming_e2e", [
                "llm_complete_and_stream_complete_match_and_release_cancelled_streams",
            ]),
        ],
    },
    "observability": {
        "sources": ["plugins/console-log/src", "crates/cordis-runtime/tests/observability_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "observability_e2e", [
                "console_log_filters_formats_isolates_stderr_and_stops_after_removal",
            ]),
        ],
    },
    "kv_events_freeze": {
        "sources": ["crates/cordis/src/events.rs", "crates/cordis-supervisor/src/manager/handlers.rs", "plugins/kv-mem-component/src", "plugins/kv-file/src", "crates/cordis-runtime/tests/kv_events_freeze_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "kv_events_freeze_e2e", [
                "kv_changed_event_and_freeze_rejection_follow_realm_and_lifecycle",
            ]),
        ],
    },
    "kv_multilanguage": {
        "sources": ["plugins/kv-py", "plugins/kv-ts", "crates/cordis-runtime/tests/languages.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "languages", [
                "three_languages_coexist_and_python_typescript_call_each_other",
                "rust_counter_continues_across_rust_python_typescript_providers",
            ]),
        ],
    },
    "jobs_e2e": {
        "sources": ["plugins/jobs/src", "plugins/jobs-api/src", "crates/cordis-runtime/tests/jobs_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "jobs_e2e", [
                "jobs_submit_status_cancel_list_isolate_callers_and_survive_restart",
            ]),
        ],
    },
    "storage_e2e": {
        "sources": ["plugins/storage/src", "plugins/storage-api/src", "crates/cordis-runtime/tests/storage_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "storage_e2e", [
                "storage_put_get_list_delete_isolate_callers_and_survive_restart",
            ]),
        ],
    },
    "secrets_e2e": {
        "sources": ["plugins/secrets/src", "plugins/secrets-api/src", "crates/cordis-runtime/tests/secrets_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "secrets_e2e", [
                "secrets_grants_absent_key_forged_caller_permissions_and_reload",
            ]),
        ],
    },
    "mcp_rpc_e2e": {
        "sources": ["plugins/mcp/src", "plugins/mcp-api/src", "crates/cordis-runtime/tests/mcp_rpc_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "mcp_rpc_e2e", [
                "mcp_service_rpc_lists_calls_and_enforces_unregister_ownership",
            ]),
        ],
    },
    "manage_legacy_e2e": {
        "sources": ["crates/cordis-runtime/src/control.rs", "crates/cordis-runtime/src/builtins.rs", "crates/cordis-runtime/tests/manage_legacy_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "manage_legacy_e2e", [
                "manage_v1_1_legacy_enforces_grants_install_replace_batch_and_shutdown",
            ]),
        ],
    },
    "manifest_policy_e2e": {
        "sources": ["crates/cordis-artifact/src/manifest_policy.rs", "crates/cordis-runtime/src/manifest.rs", "crates/cordis-runtime/tests/manifest_policy_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "manifest_policy_e2e", [
                "manifest_policy_all_branches_and_plugin_load_isolation",
            ]),
        ],
    },
    "http_and_forward_e2e": {
        "sources": ["plugins/http/src", "plugins/http-api/src", "plugins/stream-api/src", "plugins/web-api/src", "crates/cordis-runtime/tests/http_and_forward_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "http_and_forward_e2e", [
                "http_routes_unroute_fallback_streams_web_entry_and_forward_channels",
            ]),
        ],
    },
    "web_wss_and_bindings": {
        "sources": ["crates/cordis-web-deployment/src", "crates/cordis-web-deployment/tests", "crates/cordis-runtime/tests/web_wss_e2e.rs"],
        "steps": [
            ("rust", "cordis-web-deployment", "test", "bindings", [
                "isolated_web_owner_registers_and_cleans_its_committed_http_provider",
                "full_stack_owner_uses_its_committed_backend_generation_and_http_provider",
            ]),
            ("rust", "cordis-web-deployment", "test", "lifecycle", [
                "removing_owner_releases_its_context_resources",
            ]),
            ("rust", "cordis-runtime", "test", "web_wss_e2e", [
                "web_lifecycle_ws_and_wss_handshake_state_and_cleanup",
            ]),
        ],
    },
    "contract_and_kv_core": {
        "sources": ["crates/cordis-dev/src/verify.rs", "crates/cordis-dev/tests/verify.rs", "plugins/kv-contract/src"],
        "steps": [
            ("rust", "cordis-dev", "test", "verify", [
                "memory_and_file_plugins_pass_real_contract_and_receive_gate_evidence",
                "contract_violation_and_provider_exit_produce_failure_without_receipt",
            ]),
        ],
    },
    "installer_and_distribution": {
        "sources": ["plugins/installer/src", "plugins/installer/tests/installer_e2e.rs", "crates/cordis-dev/tests/scaffold.rs", "tools/release.py"],
        "steps": [
            ("rust", "cordis-installer", "test", "installer_e2e", [
                "installer_remote_install_upgrade_rollback_uninstall_preserves_unrelated_epoch",
            ]),
            ("rust", "cordis-dev", "test", "scaffold", [
                "generated_project_uses_sdk_manifest_version_at_development_revision",
                "forwarded_scaffold_builds_and_runs_native_plugins",
            ]),
            ("python_unittest", "test_release.py"),
        ],
    },
    "language_bindings_and_examples": {
        "sources": ["crates/cordis-idl/src", "crates/cordis-dev/tests/idl.rs", "crates/cordis/examples", "crates/cordis-runtime/tests/examples_and_bindings_e2e.rs"],
        "steps": [
            ("rust", "cordis-dev", "test", "idl", [
                "generated_bindings_preserve_types_and_service_behavior",
            ]),
            ("rust", "cordis-runtime", "test", "examples_and_bindings_e2e", [
                "examples_and_all_wit_bindings_build_and_verify",
            ]),
            ("example", "cordis", "plugins"),
            ("example", "cordis", "readme"),
        ],
    },
    "public_surfaces": {
        "sources": ["crates/cordis-runtime/src/cli.rs", "crates/cordis-dev/src/main.rs", "crates/cordis-runtime/tests/public_surfaces_e2e.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "public_surfaces_e2e", [
                "public_surfaces_cli_sdks_and_abi_match_declarations",
            ]),
        ],
    },
    "desktop_window": {
        "gui": True,
        "sources": ["plugins/window/src", "plugins/window-api/src", "crates/cordis-runtime/tests/window.rs"],
        "steps": [
            ("rust", "cordis-runtime", "test", "window", [
                "packed_window_recovers_once_with_backend_contexts_and_signature_preserved",
            ]),
        ],
    },
}


def run_groups(selected):
    unknown = sorted(set(selected) - set(GROUPS))
    if unknown:
        raise WitnessError(f"unknown witness groups: {unknown}")
    rev_before = clean_revision(ROOT)
    tracked = ["Cargo.toml", "Cargo.lock", "tools/system_witnesses.py"]
    for name in selected:
        tracked.extend(GROUPS[name]["sources"])
    before = _digest_files(tracked)

    executed_tests = {}
    observations = {}
    for name in selected:
        group_obs = []
        for step in GROUPS[name]["steps"]:
            if step[0] == "rust":
                ran, obs = run_rust_tests(step[1], step[2], step[3], step[4])
            elif step[0] == "example":
                ran, obs = run_cargo_example(step[1], step[2])
            elif step[0] == "python_unittest":
                ran, obs = run_python_unittest(step[1])
            else:
                raise WitnessError(f"unsupported step kind: {step[0]}")
            executed_tests.update(ran)
            group_obs.extend(obs)
        if group_obs:
            observations[name] = group_obs

    after = _digest_files(tracked)
    if before != after:
        changed = sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))
        raise WitnessError(f"source files changed during witness run: {changed}")
    rev_after = clean_revision(ROOT)
    return {
        "schema": SCHEMA,
        "status": "passed",
        "verified_revision": rev_before if rev_before and rev_before == rev_after else None,
        "groups": list(selected),
        "source_sha256": after,
        "executed_tests": executed_tests,
        "observations": observations,
    }


def main():
    parser = argparse.ArgumentParser(description="执行系统级真实见证并签发绑定修订的收据。")
    parser.add_argument("--group", action="append", dest="groups", help="指定见证分组（可重复；默认全部无头分组）")
    parser.add_argument("--include-gui", action="store_true", help="包含需要桌面 GUI 的分组（如 macOS desktop_window）")
    parser.add_argument("--list-groups", action="store_true", help="列出全部已登记见证分组")
    parser.add_argument("--output", type=Path, default=ROOT / "target/system-witnesses.json")
    args = parser.parse_args()
    if args.list_groups:
        for name, spec in GROUPS.items():
            suffix = " (gui)" if spec.get("gui") else ""
            print(f"{name}{suffix}")
        return 0
    if args.groups:
        selected = args.groups
    else:
        selected = [name for name, spec in GROUPS.items() if args.include_gui or not spec.get("gui")]
    write_evidence(args.output, {"schema": SCHEMA, "status": "running", "groups": selected})
    try:
        report = run_groups(selected)
    except (WitnessError, OSError, subprocess.CalledProcessError, ValueError) as err:
        write_evidence(args.output, {"schema": SCHEMA, "status": "failed", "error": str(err)})
        print(err, file=sys.stderr)
        return 1
    write_evidence(args.output, report)
    print(f"Passed {len(selected)} witness group(s); tests={len(report['executed_tests'])}; "
          f"verified_revision={report['verified_revision']}; evidence={args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
