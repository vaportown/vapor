#!/usr/bin/env perl
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Plays Claude Code and Codex for one session that works through every login, in
# e2e_pty_rotation.rs. The request is a piece of work in ten steps, and each login has room
# for two. It keeps the records that the installed clients keep, and it is as strict:
#
# - A conversation opens only when its file lies in this login's profile. Claude Code asks
#   before it copies another account's conversation, and goes on in a new file with a new ID.
# - What is typed stands in the editor, and Enter sends it. Every key counts, also one that
#   arrives while the client works or stands at its limit.
# - A client goes on with the work only when it can read the request and every step so far: in
#   its own conversation, in the words typed into it, or in the files that those words name.
#
# Whatever a person would lose or see twice goes into the file `wrong`.
use strict;
use warnings;
use utf8;
use Encode qw(decode_utf8 encode_utf8);
use File::Basename qw(dirname);
use File::Path qw(make_path);
use JSON::PP;
use POSIX qw(strftime);
use Time::HiRes qw(time);

use constant { STEPS => 10, ROOM => 2 };

$| = 1;
my $place = dirname($0);
my $json  = JSON::PP->new->ascii->canonical;
my $day   = decode_json(contents("$place/day.json"));

# Vapor asks who is signed in here before it answers the question about a copy.
if (($ARGV[0] // '') eq 'auth') {
    my ($name) = ($ENV{CLAUDE_CONFIG_DIR} // '') =~ m{([^/]+)/*\z};
    print qq({"loggedIn":true,"email":"$name\@example.com"}\n);
    exit 0;
}

my $login   = $ENV{VAPOR_ACCOUNT_ID};
my $codex   = $login eq 'c';
my $screens = $day->{$codex ? 'codex' : 'claude'};
my $start   = 1 + lines_in('starts');
leave('starts', $login);
leave("options-$start", join "\n", map { decode_utf8($_) } @ARGV);
$SIG{ALRM} = sub { wrong('stood still for 25 seconds'); exit 14 };
alarm 25;
system('stty', 'raw', '-echo') == 0 or die 'no terminal';

my ($pending, $rows_written, $calls, $id, $record, $open) = ('', 0, 0);
my ($model, $effort, $ultra) = chosen();
print "\e[?2004h";
print "\e[?1000h\e[?1002h\e[?1003h\e[?1004h\e[?1006h" if $day->{lively};

my $request = @ARGV && $ARGV[-1] eq $day->{request} ? pop @ARGV : undef;
wrong('the request came with a later start, too') if defined $request && $start > 1;
$codex ? new_rollout() : open_conversation();
status('idle');
work($start == 1 ? $request // typed_prompt() : typed_prompt());

# ---- The work ----

sub work {
    my ($prompt) = @_;
    can_go_on($prompt) if $start > 1;
    begin_turn($prompt);
    status('busy');
    for (1 .. ROOM) {
        my $step = 1 + lines_in('work');
        show($screens->{working});
        nothing_typed(0.3, 'at work');
        leave('work', "$step $login");
        step_done("Step $step is done.", $step == STEPS);
        next if $step < STEPS;
        status('idle');
        show($screens->{idle});
        nothing_typed(1.2, 'after the last answer');
        unlink "$ENV{CLAUDE_CONFIG_DIR}/sessions/$$.json" unless $codex;
        exit 0;
    }
    leave('limits', $login);
    refused();
    status('waiting');
    show($screens->{limit});
    after_the_refusal() if $day->{lively};
    # The terminal sends a focus or mouse report with each redraw. Let the
    # workflow set its own pace so those reports cannot trigger more redraws
    # and keep the previous client's output queue full during the switch.
    while ($day->{lively} && !$codex) {
        workflow_report();
        nothing_typed(0.1, 'at the limit');
    }
    nothing_typed(60, 'at the limit');
}

# Everything that this client can read must tell it what to do and what is done.
sub can_go_on {
    my ($prompt) = @_;
    my $known = join "\n", $prompt, contents($record), map { $_->[1] } files_named_in($prompt);
    my @lost = grep { index($known, $_) < 0 } $day->{request},
        map { "Step $_ is done." } 1 .. lines_in('work');
    return unless @lost;
    wrong("doesn't know: " . join(' ', @lost));
    exit 9;
}

# The files that the words name, each with its text: a handoff, and the conversation it names.
sub files_named_in {
    my ($prompt) = @_;
    my @files;
    while ($prompt =~ m{(/[^`"\s]+\.json)}g) {
        my ($path, $text) = ($1, contents($1));
        push @files, [$path, $text];
        my $history = $text ? decode_json($text)->{staged_transcript_path} : undef;
        push @files, [$history, contents($history)] if $history;
    }
    return @files;
}

# ---- The keys ----

# What was typed within this time, without what the terminal reports by itself: the focus, the
# mouse, and the edges of a paste.
sub keys_within {
    my ($seconds) = @_;
    my $ready = '';
    vec($ready, fileno(STDIN), 1) = 1;
    return '' unless select($ready, undef, undef, $seconds) > 0;
    sysread(STDIN, my $read, 65536) or exit 3;
    $pending .= $read;
    $pending =~ s/\e\[(?:[IO]|<\d+;\d+;\d+[Mm]|20[01]~)//g;
    my $rest = $pending =~ s/(\e(?:\[[<\d;]*)?)\z// ? $1 : '';
    (my $typed, $pending) = ($pending, $rest);
    return $typed;
}

sub nothing_typed {
    my ($seconds, $where) = @_;
    my $until = time + $seconds;
    while ((my $left = $until - time) > 0) {
        my $typed = keys_within($left);
        wrong("got keys $where: " . quoted($typed)) if length $typed;
    }
}

sub typed_prompt {
    show($screens->{idle});
    my $typed = '';
    until ($typed =~ /\r/) {
        $typed .= keys_within(30);
        my ($draft) = $typed =~ /\A([^\r]*)/;
        show(with_draft($screens->{idle}, $draft)) if length $draft;
    }
    my ($prompt, $more) = $typed =~ /\A([^\r]*)\r(.*)\z/s;
    leave('typed', $login);
    leave("prompt-$start", $prompt);
    wrong('got keys after the prompt: ' . quoted($more)) if length $more;
    return $prompt;
}

# The installed clients break a long draft at the edge of the pane.
sub with_draft {
    my ($frame, $text) = @_;
    my $draft = join "\r\n  ", $text =~ /(.{1,76})/gs;
    $codex
        ? $frame =~ s/› Ask Codex to do anything/› $draft/
        : $frame =~ s/❯ \r\n/❯ $draft\r\n/;
    return $frame;
}

# ---- Claude Code ----

sub open_conversation {
    my $folder = "$ENV{CLAUDE_CONFIG_DIR}/projects/$day->{slug}";
    make_path($folder);
    my $named = option('--resume');
    if (!defined $named) {
        $id     = option('--session-id') // sprintf '0f8e6c1a-cccc-4bbb-8ccc-%012d', $start;
        $record = "$folder/$id.jsonl";
        return add(owner());
    }
    ($id, $record) = ($named, "$folder/$named.jsonl");
    if (!-f $record) {
        wrong("looked for conversation $named in vain");
        print "No conversation found with session ID: $named\r\n";
        exit 1;
    }
    my @old = map { decode_json($_) } split /\n/, contents($record);
    my ($owner) = map { $_->{accountUuid} } reverse grep { $_->{type} eq 'session-owner' } @old;
    $screens->{idle} = $screens->{history};
    return if $owner eq $login;
    answer_the_question();
    $id     = sprintf '0f8e6c1a-aaaa-4bbb-8ccc-%012d', $start;
    $record = "$folder/$id.jsonl";
    add(owner(), map { +{ %$_, sessionId => $id, forkedFrom => { sessionId => $named } } }
            grep { $_->{type} ne 'session-owner' } @old);
    $screens->{idle} =~ s/(\r\n─)/\r\n∷ Copied to $login\@example.com. The original stays with the account that started it.\r\n$1/;
}

sub answer_the_question {
    my @keys = ("\e[B", "\e[B", "\r", "\e[A", "\r");
    for my $n (0 .. $#keys) {
        (my $frame = $screens->{copy}[$n]) =~ s/user\@example\.com/$login\@example.com/g;
        show($frame);
        my $typed = '';
        until ($typed eq $keys[$n]) {
            $typed .= keys_within(30);
            next if index($keys[$n], $typed) == 0;
            wrong('got other keys at the question about the copy: ' . quoted($typed));
            exit 9;
        }
    }
}

# The row that says whose conversation this is comes first. Its keys keep Claude Code's order.
sub owner {
    return qq({"type":"session-owner","accountUuid":"$login","organizationUuid":"o","via":"login","sessionId":"$id"});
}

sub claude_row {
    my ($type, $message, %more) = @_;
    return { type => $type, message => $message, sessionId => $id, cwd => $day->{cwd},
        isSidechain => JSON::PP::false, userType => 'external', version => '2.1.357',
        uuid => sprintf('0f8e6c1a-dddd-4bbb-%04d-%012d', $start, ++$rows_written),
        timestamp => now(), %more };
}

sub claude_answer {
    my ($stop, $content, %more) = @_;
    return claude_row('assistant', { id => "msg_${start}_$rows_written", type => 'message',
        role => 'assistant', model => $model, stop_reason => $stop, content => $content },
        effort => $effort, %more);
}

sub status {
    my ($status) = @_;
    return if $codex;
    make_path("$ENV{CLAUDE_CONFIG_DIR}/sessions");
    my $path = "$ENV{CLAUDE_CONFIG_DIR}/sessions/$$.json";
    open my $file, '>', "$path.new" or die $!;
    print $file $json->encode({ pid => $$, sessionId => $id, cwd => $day->{cwd},
        kind => 'interactive', status => $status });
    close $file;
    rename "$path.new", $path or die $!;
}

# ---- Codex ----

sub new_rollout {
    my $folder = "$ENV{CODEX_HOME}/sessions/2026/12/22";
    make_path($folder);
    $id     = sprintf '019b4f00-aaaa-7bbb-8ccc-%012d', $start;
    $record = "$folder/rollout-2026-12-22T12-00-00-$id.jsonl";
    # Codex holds its file open, and Vapor finds the conversation by that.
    open $open, '>>', $record or die $!;
    $open->autoflush(1);
    add(codex_row('session_meta', { id => $id, cwd => $day->{cwd}, source => 'cli',
        originator => 'codex_cli_rs', cli_version => '0.179.0', model_provider => 'openai',
        timestamp => now() }));
    wrong('was asked to resume a conversation of Claude Code') if grep { $_ eq 'resume' } @ARGV;
}

sub codex_row {
    my ($type, $payload) = @_;
    return { timestamp => now(), type => $type, payload => $payload };
}

sub codex_words {
    my ($role, $kind, $text) = @_;
    return codex_row('response_item',
        { type => 'message', role => $role, content => [{ type => $kind, text => $text }] });
}

# ---- What both of them write ----

sub begin_turn {
    my ($prompt) = @_;
    if ($codex) {
        add(codex_row('event_msg', { type => 'task_started', turn_id => "turn-$start" }),
            codex_row('turn_context', { turn_id => "turn-$start", cwd => $day->{cwd},
                model => $model, effort => $effort }),
            codex_words('user', 'input_text', $prompt),
            codex_row('event_msg', { type => 'user_message', message => $prompt }));
    } else {
        add(claude_row('attachment', undef, attachment => { type => 'ultra_effort_enter' })) if $ultra;
        add(claude_row('user', { role => 'user', content => $prompt }));
    }
    # What it reads now stands in its conversation, and goes along with every later copy of it.
    called("cat $_->[0]", decode_utf8($_->[1])) for files_named_in($prompt);
}

sub step_done {
    my ($text, $last) = @_;
    return add(claude_answer('end_turn', [{ type => 'text', text => $text }])) if $last && !$codex;
    called('make check', 'ok', $text);
}

# One command with its output. The agent may have said something before it.
sub called {
    my ($command, $output, $said) = @_;
    my $call = "call_${start}_" . ++$calls;
    if ($codex) {
        add(defined $said ? codex_words('assistant', 'output_text', $said) : (),
            codex_row('response_item', { type => 'function_call', name => 'shell',
                call_id => $call, arguments => $json->encode({ command => $command }) }),
            codex_row('response_item', { type => 'function_call_output', call_id => $call,
                output => $output }));
        return;
    }
    add(claude_answer('tool_use', [defined $said ? { type => 'text', text => $said } : (),
            { type => 'tool_use', id => $call, name => 'Bash', input => { command => $command } }]),
        claude_row('user', { role => 'user',
            content => [{ type => 'tool_result', tool_use_id => $call, content => $output }] }));
}

sub refused {
    if ($codex) {
        my $error = { message => 'You hit your usage limit.', codex_error_info => 'usage_limit_exceeded' };
        return add(codex_row('event_msg', { type => 'error', %$error }),
            codex_row('event_msg', { type => 'task_complete', turn_id => "turn-$start",
                last_agent_message => undef, error => $error }));
    }
    add(claude_row('assistant', { model => '<synthetic>', role => 'assistant', content => [{
            type => 'text', text => "You've hit your weekly limit · resets Dec 28 at 1pm" }] },
        isApiErrorMessage => JSON::PP::true, error => 'rate_limit',
        apiError => 'usage_limit_reached', apiErrorStatus => 429));
}

# Claude Code goes on writing after a refusal, and its background work goes on reporting.
sub after_the_refusal {
    return if $codex;
    add({ type => 'ai-title', aiTitle => 'Ten steps', sessionId => $id },
        claude_row('system', undef, subtype => 'local_command',
            content => '<command-name>/rate-limit-options</command-name>'));
}

sub workflow_report {
    return if $codex;
    print "\e]7501;state=working:id=workflow:app=claude-code:progress=", 10 + int(rand 80), "\a";
}

# ---- Small things ----

# The model, the level, and the switch that the options of this start ask for.
sub chosen {
    my $all = join "\n", @ARGV;
    my ($level) = $codex ? $all =~ /model_reasoning_effort="(\w+)"/ : option('--effort');
    my $named = option('--model') // option('-m');
    # Claude Code's own name for the newest Opus. Its records have the full one.
    $named = 'claude-opus-5-6' if ($named // '') eq 'opus';
    return ($named // ($codex ? 'gpt-6.3-astra' : 'claude-opus-5-6'), $level // 'medium',
        $all =~ /"ultracode":\s*true/);
}

sub option {
    my ($name) = @_;
    for my $n (0 .. $#ARGV) {
        return $ARGV[$n + 1] if $ARGV[$n] eq $name;
        return $1 if $ARGV[$n] =~ /\A\Q$name\E=(.*)\z/s;
    }
    return undef;
}

# A row is ready text or something to encode.
sub add {
    my $text = join '', map { (ref $_ ? $json->encode($_) : $_) . "\n" } @_;
    return print $open $text if $codex;
    open my $file, '>>', $record or die $!;
    print $file $text;
    close $file or die $!;
}

# One frame is one unit, as in the installed clients.
sub show { print encode_utf8("\e[?2026h$_[0]\e[?2026l") }

# With milliseconds, as the clients write it. Vapor takes no row for this client's work that is
# older than the client.
sub now {
    my $now = time;
    return strftime('%Y-%m-%dT%H:%M:%S', gmtime $now) . sprintf '.%03dZ', ($now - int $now) * 1000;
}

sub contents {
    my ($path) = @_;
    open my $file, '<', $path or return '';
    local $/;
    return <$file> // '';
}

sub lines_in { return scalar(() = contents("$place/$_[0]") =~ /\n/g) }

sub leave {
    my ($name, $line) = @_;
    open my $file, '>>', "$place/$name" or die $!;
    print $file encode_utf8("$line\n");
    close $file or die $!;
}

sub wrong { leave('wrong', "Client $start, on login $login, $_[0]") }

sub quoted { return $json->allow_nonref->encode($_[0]) }
