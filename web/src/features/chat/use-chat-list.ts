import { useQuery } from "@tanstack/react-query";
import { useApi, useMachine } from "@/lib/machines/context";
import { mq } from "@/lib/machines/query";

export function useChatList() {
  const api = useApi();
  const machine = useMachine();
  return useQuery({
    queryKey: mq(machine, "chats"),
    queryFn: async () => (await api.GET("/api/chats")).data?.chats ?? [],
    refetchInterval: 15_000,
  });
}
