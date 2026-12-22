# An agent that speaks the Agent Client Protocol and does what a prompt's `{"do": [STEP...]}` says;
# any other prompt it answers with its own text. It appends each line it receives to the file named
# by its first argument. A step before `answer` comes in the turn, one after it once the turn was
# answered. It keeps no session: opening one replays a fixed turn. A second argument holds steps to
# do instead of answering a method, by its name, or at the start, by `start`.
use strict;
use warnings;
use JSON::PP;
use Time::HiRes 'sleep';

my $json = JSON::PP->new->utf8->canonical;
my $instead = $json->decode($ARGV[1] // '{}');
my ($id, $answered);
open(my $log, '>>', $ARGV[0]) or die $!;
$log->autoflush(1);
STDOUT->autoflush(1);

sub reply { print $json->encode({ jsonrpc => '2.0', @_ }), "\n" }

sub update {
    my (%update) = @_;
    reply(method => 'session/update', params => { sessionId => 's1', update => \%update });
}

sub chunk {
    my ($text, $message) = @_;
    update(
        sessionUpdate => 'agent_message_chunk',
        content => { type => 'text', text => $text },
        $message ? (messageId => $message) : (),
    );
}

my %step = (
    say => \&chunk,
    big => sub { chunk('x' x $_[0]) },
    tool => sub { update(sessionUpdate => 'tool_call', toolCallId => 't1', title => $_[0]) },
    print => sub { print "$_[0]\n" },
    warn => sub { print STDERR "$_[0]\n" },
    ask => sub { reply(id => 'ask', method => $_[0], params => $_[1]); receive() },
    request => sub { reply(id => $_[0], method => 'session/request_permission', params => $_[1]) },
    # Its replies fill the agent's input, unless it reads them.
    flood => sub { reply(id => 'flood', method => 'none') for 1 .. $_[0] },
    withdraw => sub { reply(method => '$/cancel_request', params => { requestId => $_[0] }) },
    receive => \&receive,
    read_to => sub { while ((receive()->{id} // '') ne $_[0]) {} },
    # Until its input ends, or for good when the file is there.
    hold => sub { receive() unless @_ && -e $_[0] },
    replay => sub {
        update(sessionUpdate => 'user_message_chunk', content => { type => 'text', text => 'An earlier prompt' });
        chunk('An earlier answer.');
        reply(id => $id, result => {});
    },
    result => sub { reply(id => $id, result => $_[0]) },
    # A child in the agent's process group, whose ID goes to the file.
    child => sub {
        my $pid = fork() // die $!;
        exec('/bin/sleep', '60') unless $pid;
        open(my $file, '>', $_[0]) or die $!;
        print $file "$pid\n";
    },
    run => sub { system('sh', '-c', $_[0]) },
    wait => sub {
        # A test that failed leaves no file, but its directory goes.
        until (-e $_[0]) { exit 0 unless -e $ARGV[0]; sleep 0.02 }
    },
    exit => sub { exit $_[0] },
    close => sub { close($_[0] eq 'input' ? *STDIN : *STDOUT) },
    foreign => sub {
        reply(method => 'session/update', params => { sessionId => 's2', update => {
            sessionUpdate => 'agent_message_chunk', content => { type => 'text', text => $_[0] } } });
    },
    answer => sub { reply(id => $id, result => { stopReason => $_[0] }); $answered = 1 },
    fail => sub { reply(id => $id, error => $_[0]); $answered = 1 },
);

sub receive {
    my $line = <STDIN> // exit 0;
    print $log $line;
    return $json->decode($line);
}

sub act {
    for (@{ $_[0] }) {
        my ($name, @arguments) = @$_;
        $step{$name}->(@arguments);
    }
}

act($instead->{start} // []);
while (my $message = receive()) {
    ($id, my $method) = @$message{qw(id method)};
    if ($instead->{$method}) {
        act($instead->{$method});
    } elsif ($method eq 'initialize') {
        reply(id => $id, result => { protocolVersion => 1, agentInfo => { name => 'scripted', version => '1' },
            agentCapabilities => { loadSession => JSON::PP::true } });
    } elsif ($method eq 'session/new') {
        reply(id => $id, result => { sessionId => 's1' });
    } elsif ($method eq 'session/load') {
        act([['replay']]);
    } elsif ($method eq 'session/prompt') {
        my $text = $message->{params}{prompt}[0]{text};
        my $steps = $text =~ /(\{"do".*\})/s ? $json->decode($1)->{do} : [[say => $text]];
        $answered = 0;
        act($steps);
        reply(id => $id, result => { stopReason => 'end_turn' }) unless $answered;
    }
}
