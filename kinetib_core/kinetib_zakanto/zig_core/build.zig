const std = @import("std");

pub fn build(b: *std.Build) void {
    const target = b.standardTargetOptions(.{});
    const optimize = b.standardOptimizeOption(.{});

    const core_mod = b.createModule(.{
        .root_source_file = b.path("src/lib.zig"),
        .target = target,
        .optimize = optimize,
        .pic = true,
    });

    const lib = b.addLibrary(.{
        .name = "zakanto_core",
        .root_module = core_mod,
        .linkage = .static,
    });

    b.installArtifact(lib);

    const lib_unit_tests = b.addTest(.{
        .root_module = core_mod,
    });
    const run_lib_unit_tests = b.addRunArtifact(lib_unit_tests);
    const test_step = b.step("test", "Run unit tests for zakanto_core");
    test_step.dependOn(&run_lib_unit_tests.step);
}
