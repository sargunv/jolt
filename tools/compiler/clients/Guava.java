import com.google.common.collect.ImmutableList;
import com.google.common.collect.ImmutableMap;
import com.google.common.collect.Multimaps;
import com.google.common.graph.GraphBuilder;
import com.google.common.graph.Graphs;
import com.google.common.graph.MutableGraph;
import com.google.common.reflect.TypeToken;
import com.google.common.util.concurrent.Futures;
import com.google.common.util.concurrent.ListenableFuture;
import com.google.common.util.concurrent.MoreExecutors;
import com.google.common.util.concurrent.SettableFuture;
import java.util.List;
import java.util.concurrent.Executors;

class Guava {
    static void collections() {
        var names = ImmutableList.of("oak", "elm", "pine", "oak", "cedar");
        System.out.println(Multimaps.index(names, String::length).inverse());
        var totals = names.stream().collect(
                ImmutableMap.toImmutableMap(String::length, name -> 1, Integer::sum));
        System.out.println(totals);
        var type = new TypeToken<ImmutableList<String>>() {};
        System.out.println(type.resolveType(List.class.getTypeParameters()[0]));
        System.out.println(type.isSubtypeOf(new TypeToken<List<? extends CharSequence>>() {}));
    }

    static void graphs() {
        MutableGraph<String> builds = GraphBuilder.directed().build();
        builds.putEdge("cli", "compile");
        builds.putEdge("compile", "parse");
        builds.putEdge("cli", "format");
        builds.putEdge("format", "parse");
        System.out.println(ImmutableList.sortedCopyOf(Graphs.reachableNodes(builds, "cli")));
        System.out.println(Graphs.hasCycle(builds));
        builds.putEdge("parse", "cli");
        System.out.println(Graphs.hasCycle(builds));
    }

    static void futures() throws Exception {
        var direct = MoreExecutors.directExecutor();
        try (var worker = Executors.newSingleThreadExecutor()) {
            SettableFuture<Integer> input = SettableFuture.create();
            ListenableFuture<Integer> doubled = Futures.transform(input, x -> x * 2, worker);
            var failed = Futures.<Integer>immediateFailedFuture(new IllegalArgumentException("bad"));
            var recovered = Futures.catching(failed, IllegalArgumentException.class,
                    e -> e.getMessage().length(), direct);
            var both = Futures.allAsList(doubled, recovered);
            if (both.isDone()) throw new AssertionError("completed before input");
            input.set(21);
            System.out.println(both.get());
        }

        SettableFuture<Integer> pending = SettableFuture.create();
        Futures.transform(pending, x -> x + 1, direct).cancel(false);
        System.out.println(pending.isCancelled());
    }

    public static void main(String[] args) throws Exception {
        collections();
        graphs();
        futures();
    }
}
